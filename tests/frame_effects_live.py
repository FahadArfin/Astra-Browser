"""Probe frame effects on an owned Astra window on the isolated test desktop."""

import argparse
from contextlib import contextmanager
import ctypes
from ctypes import wintypes as w
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import time

from address_dpi_live import measure_address_dpi
from appearance_live import (
    AppearanceBrowser, MICA_CONTROL, WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE,
    capture as capture_appearance, geometry, windows_appearance,
)
from chrome_icon_probe import verify_chrome_icons
from isolated_checks import check_desktop
from monitor_window_states import SC_MAXIMIZE, check_window_states
from performance_settings import START_FRESH
from resize_viewports_live import check_resize_viewports, install_viewport_probe
from smoke import PW_RENDERFULLCONTENT, Smoke, SmokeFailure, WM_CLOSE, bind, loopback_fixture, win_error
from titlebar import HTCAPTION, HTMAXBUTTON, SC_RESTORE, TitleBar, VK_F11, WM_SYSCOMMAND, packed_point
from visual import edit_rect, pixel
from wheel_live import IsolatedWheel
from wizard import assert_equal, disposable_workspace


SWP_NOMOVE = 0x0002
SWP_NOZORDER = 0x0004
SWP_NOACTIVATE = 0x0010
POSITION_FLAGS = SWP_NOZORDER | SWP_NOACTIVATE
WM_GETMINMAXINFO = 0x0024
WM_MOUSEMOVE = 0x0200
WM_MOUSELEAVE = 0x02A3
WM_LBUTTONDOWN = 0x0201
WM_LBUTTONUP = 0x0202
SPI_GETCLIENTAREAANIMATION = 0x1042
DWMWA_WINDOW_CORNER_PREFERENCE = 33
DWMWCP_DONOTROUND = 1
DWMWCP_ROUND = 2
DWMWA_SYSTEMBACKDROP_TYPE = 38
DWMSBT_NONE = 1
DWMSBT_MAINWINDOW = 2
UNAVAILABLE_DWM = {0x80070057, 0x80070032, 0x80004001, 0x80263001}


class MinMaxInfo(ctypes.Structure):
    _fields_ = [
        ("reserved", w.POINT),
        ("max_size", w.POINT),
        ("max_position", w.POINT),
        ("min_track_size", w.POINT),
        ("max_track_size", w.POINT),
    ]


@contextmanager
def physical_pixels():
    user = ctypes.WinDLL("user32", use_last_error=True)
    switch = bind(user, "SetThreadDpiAwarenessContext", w.HANDLE, w.HANDLE)
    previous = switch(ctypes.c_void_p(-4))  # DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2
    if not previous:
        raise win_error("SetThreadDpiAwarenessContext")
    try:
        yield
    finally:
        if not switch(previous):
            raise win_error("Restore thread DPI awareness context")


class FrameBrowser(AppearanceBrowser):
    def capture_owned(self, frame, flags, top_height=None):
        with physical_pixels():
            return super().capture_owned(frame, flags, top_height)


class FrameProbe:
    def __init__(self, smoke, isolated, frame, report):
        self.smoke, self.isolated, self.frame = smoke, isolated, frame
        self.browser = smoke.browser
        self.thread = isolated.window_thread(self.browser, frame)
        self.edit = self.browser.address(frame)
        self.title = TitleBar(smoke, frame)
        self.report = report
        self.place = bind(isolated.user, "SetWindowPos", w.BOOL, w.HWND, w.HWND,
                          ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_int, w.UINT)
        dwm = ctypes.WinDLL("dwmapi")
        self.get_attribute = bind(dwm, "DwmGetWindowAttribute", ctypes.c_long,
                                  w.HWND, w.DWORD, w.LPVOID, w.DWORD)

    def position(self, x=0, y=0, width=0, height=0, flags=0):
        self.browser.require_owned(self.frame)
        if not self.place(self.frame, None, x, y, width, height, POSITION_FLAGS | flags):
            raise win_error("SetWindowPos on owned frame")

    def command(self, message, value=0, extra=0):
        return self.browser.scalar(self.frame, message, value, extra)

    def state(self, *, resizing=False):
        return geometry(self.smoke, self.title, self.edit, during_resize=resizing)

    def snap_hit_targets(self):
        title = self.title
        result = self.report["snap"] = {
            "hit": title.expect_hit("native maximize target", title.buttons()["maximize"], HTMAXBUTTON),
            "hit_status": "verified",
            "minimum_layout_status": "started",
            "flyout_status": "unverified",
        }
        limits = MinMaxInfo()
        # This system message synchronously marshals the MINMAXINFO for the owned frame.
        self.command(WM_GETMINMAXINFO, extra=ctypes.addressof(limits))
        minimum = (limits.min_track_size.x, limits.min_track_size.y)
        result["minimum_tracking_size_px"] = minimum
        size = (title.px(330), title.px(240))
        if not (0 < minimum[0] <= size[0] and 0 < minimum[1] <= size[1]):
            raise SmokeFailure(f"Native minimum tracking size {minimum} exceeds the compact frame {size}")

        original = title.bounds(self.frame)

        def compact_layout():
            left, top, right, bottom = title.bounds(self.frame)
            if (right - left, bottom - top) != size:
                return None
            width = title.client_width()
            y = title.px(20)
            # The 60 epx inset lies inside the narrow and standard maximize targets.
            maximize = title.hit(title.screen_point(width - title.px(60), y))
            if maximize != HTMAXBUTTON:
                return None
            drag = next((x for x in range(width - title.px(200), width - title.px(140), title.px(4))
                         if title.hit(title.screen_point(x, y)) == HTCAPTION), None)
            address = edit_rect(self.smoke, self.frame, self.edit)
            origin_x, _ = title.screen_point(0, 0)
            start = address["left"] - origin_x
            if drag is None or not (0 <= start < start + address["width"] <= width):
                return None
            return {
                "size_px": size,
                "client_width_px": width,
                "maximize_hit": maximize,
                "drag_hit_x_px": drag,
                "address_width_px": address["width"],
                "address_hit": title.verify_address(self.edit),
            }

        try:
            self.position(width=size[0], height=size[1], flags=SWP_NOMOVE)
            result["minimum_layout"] = self.smoke.wait(
                "integrated title and address controls at 330 by 240 effective pixels", compact_layout,
            )
        finally:
            left, top, right, bottom = original
            self.position(left, top, right - left, bottom - top)
        self.smoke.wait(
            "restored native caption target",
            lambda: title.bounds(self.frame) == original
            and title.hit(title.buttons()["maximize"]) == HTMAXBUTTON,
        )
        result["minimum_layout_status"] = "verified"

    def attribute(self, attribute):
        self.browser.require_owned(self.frame)
        value = ctypes.c_int(-1)
        hr = self.get_attribute(self.frame, attribute, ctypes.byref(value), ctypes.sizeof(value))
        return {"value": value.value} if hr == 0 else {"hresult": f"0x{hr & 0xffffffff:08x}"}

    def dwm_check(self, name, attribute, initial, transitions):
        result = self.report[name] = {"status": "unverified", "initial": self.attribute(attribute)}
        if "hresult" in result["initial"]:
            hr = int(result["initial"]["hresult"], 16)
            if hr not in UNAVAILABLE_DWM:
                raise SmokeFailure(f"{name} readback failed with HRESULT 0x{hr:08x}")
            result["reason"] = "DWM did not expose this attribute for the test window"
            return
        assert_equal(result["initial"]["value"], initial, f"Initial {name}")
        for label, action, expected in transitions:
            action()
            result[label] = self.smoke.wait(
                f"DWM {name} value {expected}",
                lambda: state if (state := self.attribute(attribute)).get("value") == expected else None,
            )
        result["status"] = "verified"

    def appearance(self):
        normal_bounds = self.title.bounds(self.frame)

        def fullscreen(on, *, maximized=False):
            self.browser.key(self.frame, VK_F11)
            self.smoke.wait(
                f"fullscreen {on}, maximized {maximized}",
                lambda: bool(self.browser.native.visible(self.edit)) != on
                and bool(self.title.is_zoomed(self.frame)) == maximized,
            )

        def maximize():
            self.command(WM_SYSCOMMAND, SC_MAXIMIZE)
            self.smoke.wait("native maximize before corner readback", lambda: self.title.is_zoomed(self.frame))

        def restore():
            self.command(WM_SYSCOMMAND, SC_RESTORE)
            self.title.wait_restored(normal_bounds)

        def mica(on):
            dialog = self.browser.settings(self.isolated)
            self.browser.set_checkbox(dialog, MICA_CONTROL, on)
            self.browser.save(dialog)

        self.dwm_check("corner_preference", DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, (
            ("fullscreen", lambda: fullscreen(True), DWMWCP_DONOTROUND),
            ("restored", lambda: fullscreen(False), DWMWCP_ROUND),
            ("maximized", maximize, DWMWCP_ROUND),
            ("fullscreen_from_maximized", lambda: fullscreen(True), DWMWCP_DONOTROUND),
            ("returned_to_maximized", lambda: fullscreen(False, maximized=True), DWMWCP_ROUND),
            ("native_restore", restore, DWMWCP_ROUND),
        ))
        windows = windows_appearance(self.isolated.user)
        enabled = DWMSBT_NONE if windows["contrast"] else DWMSBT_MAINWINDOW
        self.dwm_check("mica_backdrop", DWMWA_SYSTEMBACKDROP_TYPE, enabled, (
            ("disabled", lambda: mica(False), DWMSBT_NONE),
            ("enabled", lambda: mica(True), enabled),
            ("fullscreen", lambda: fullscreen(True), DWMSBT_NONE),
            ("restored", lambda: fullscreen(False), enabled),
        ))
        result = self.report["mica_backdrop"]
        fallback = result["contrast_fallback"] = {"status": "unverified"}
        if not windows["contrast"]:
            fallback["reason"] = "Windows contrast theme is inactive"
        elif result["status"] != "verified":
            fallback["reason"] = "DWM backdrop readback is unavailable"
        else:
            dialog = self.browser.settings(self.isolated)
            checked = self.browser.checkbox_state(self.browser.control(dialog, MICA_CONTROL))
            assert_equal(checked, True, "Saved Mica setting under a Windows contrast theme")
            self.browser.post(dialog, WM_CLOSE)
            self.browser.wait("Astra Settings to close", lambda: not self.browser.owns(dialog))
            sample = capture_appearance(self.smoke, self.title, self.edit,
                                        "mica-contrast-fallback", "contrast", windows)
            fallback.update(mica_enabled=checked, caption_gap_rgb=sample["caption_gap_rgb"],
                            expected_window_rgb=windows["window_rgb"], screenshot=sample["screenshot"])
            assert_equal(list(sample["caption_gap_rgb"]), windows["window_rgb"],
                         "High-contrast caption grip with Mica enabled")
            fallback["status"] = "verified"

    def resize_bursts(self):
        px = self.title.px
        sizes = [(px(width), px(height)) for width, height in ((980, 640), (830, 570), (660, 520))]
        result = self.report["resize"] = {"status": "started", "baselines": [], "bursts": []}

        def set_size(size):
            self.position(width=size[0], height=size[1], flags=SWP_NOMOVE)

        def at_size(size):
            state = self.state()
            return state if state and state["window_size"] == list(size) else None

        for size in sizes:
            set_size(size)
            previous = result["baselines"][-1] if result["baselines"] else None
            last_sample = None

            def settled():
                nonlocal last_sample
                state = at_size(size)
                # geometry() can read the EDIT just before the caption reports
                # the new layout. Require a narrower EDIT and two matching polls.
                if state and previous and (
                    state["address_edit_in_client"]["width"] >= previous["address_edit_in_client"]["width"]
                ):
                    state = None
                repeated = state == last_sample
                last_sample = state
                return state if repeated else None

            result["baselines"].append(self.smoke.wait(f"steady frame and address layout at {size}", settled))

        self.command(WM_ENTERSIZEMOVE)
        try:
            for target in (1, 2, 0):
                burst = [sizes[index] for index in (0, 2, 1, 0, 1, 2, 0, target)]
                began = time.perf_counter()
                for size in burst:
                    set_size(size)
                row = {"sizes": burst, "request_ms": round(1000 * (time.perf_counter() - began), 2)}
                result["bursts"].append(row)
                expected = result["baselines"][target]

                def preview():
                    state = self.state(resizing=True)
                    if (state and state["window_size"] == expected["window_size"]
                            and state["address_edit_in_client"] == expected["address_edit_in_client"]):
                        return state
                    return None

                row["in_sizing_state"] = self.smoke.wait(f"latest native layout at {sizes[target]}", preview)
                row["observed_ms"] = round(1000 * (time.perf_counter() - began), 2)
        finally:
            self.command(WM_EXITSIZEMOVE)
        expected = result["baselines"][0]
        restored = self.smoke.wait(
            "final resize layout and caption hit targets",
            lambda: state if (state := at_size(sizes[0])) == expected else None,
        )
        result.update(status="verified", final=restored)

    def monitor_icons(self, result):
        windows = windows_appearance(self.isolated.user)
        theme = windows.get("app_theme", "contrast")
        appearance = {"requested_palette": theme}
        if not windows["contrast"]:
            appearance = capture_appearance(
                self.smoke, self.title, self.edit, f"monitor-icons-{self.title.dpi}", theme, windows,
                expect_accent=False,
            )
        # The split fixture leaves multiple painted tab-close buttons. The
        # single-tab appearance fixture measures that silhouette separately.
        verify_chrome_icons(self.smoke, self.title, appearance, windows, result, include_tab_close=False)

    def monitor_dpi(self, *, check_secondary=True):
        user = self.isolated.user
        current = bind(user, "MonitorFromWindow", w.HANDLE, w.HWND, w.DWORD)
        context = bind(user, "GetWindowDpiAwarenessContext", w.HANDLE, w.HWND)
        awareness = bind(user, "AreDpiAwarenessContextsEqual", w.BOOL, w.HANDLE, w.HANDLE)
        assert_equal(bool(awareness(context(self.frame), ctypes.c_void_p(-4))), True,
                     "Astra frame per-monitor V2 awareness")
        origin = current(self.frame, 2)
        if not origin:
            raise win_error("MonitorFromWindow")
        initial = self.title.dpi
        result = self.report["dpi"] = {"status": "checking", "initial_dpi": initial,
                                      "mixed_dpi": {"status": "unverified", "moves": []}}
        if check_secondary:
            secondary = self.report["secondary_monitor"] = {
                "status": "unverified", "displays": [],
                "reason": "The isolated desktop has no secondary display",
            }
        original = self.title.bounds(self.frame)
        result["native_edit_height"] = edit_rect(self.smoke, self.frame, self.edit)["height"]
        assert_equal(result["native_edit_height"], self.title.px(22), "DPI-scaled native edit height")
        result["status"] = "verified"
        monitor_callback = ctypes.WINFUNCTYPE(w.BOOL, w.HANDLE, w.HDC, ctypes.POINTER(w.RECT), w.LPARAM)
        enum = bind(user, "EnumDisplayMonitors", w.BOOL, w.HDC, ctypes.POINTER(w.RECT),
                    monitor_callback, w.LPARAM)
        monitors = {}

        @monitor_callback
        def visit(monitor, _dc, bounds, _unused):
            r = bounds.contents
            monitors[monitor] = (r.left, r.top, r.right, r.bottom)
            return True

        if not enum(None, None, visit, 0):
            raise win_error("EnumDisplayMonitors")
        transition = result["mixed_dpi"]
        transition["monitor_count"] = len(monitors)

        def sample(monitor, read_font):
            self.smoke.wait("owned frame on target monitor", lambda: current(self.frame, 0) == monitor)
            self.title = TitleBar(self.smoke, self.frame)

            def scaled_edit():
                height = edit_rect(self.smoke, self.frame, self.edit)["height"]
                return height if height == self.title.px(22) else None

            return {
                "monitor_rect": monitors[monitor],
                "dpi": self.title.dpi,
                "edit_height": self.smoke.wait("native address edit scaled to target monitor", scaled_edit),
                "address_font": read_font(),
            }

        for monitor, (left, top, right, bottom) in monitors.items():
            if monitor == origin:
                continue
            width, height = (right - left) * 3 // 4, (bottom - top) * 3 // 4
            with measure_address_dpi(self) as read_font:
                self.position(left + (right - left - width) // 2,
                              top + (bottom - top - height) // 2, width, height)
                move = sample(monitor, read_font)
            transition["moves"].append(move)
            if check_secondary:
                if move["dpi"] != initial:
                    self.monitor_icons(transition)
                check_window_states(self, monitor, secondary)
            if move["dpi"] != initial:
                with measure_address_dpi(self) as read_font:
                    x, y, right, bottom = original
                    self.position(x, y, right - x, bottom - y)
                    returned = sample(origin, read_font)
                transition["return_to_origin"] = returned
                assert_equal(returned["dpi"], initial, "DPI restored on starting monitor")
                assert_equal(returned["address_font"]["span_px"], move["address_font"]["initial_span_px"],
                             "Address glyph advances restored on starting monitor")
                transition["status"] = "verified"
                break
        if transition["status"] == "unverified":
            transition["reason"] = "The isolated desktop has no second monitor with a different effective DPI"
            if check_secondary:
                transition["chrome_icons"] = {"status": "unverified", "reason": transition["reason"]}

    def motion(self):
        user = self.isolated.user
        prefs = windows_appearance(user)
        query = bind(user, "SystemParametersInfoW", w.BOOL, w.UINT, w.UINT, w.LPVOID, w.UINT)
        enabled = w.BOOL()
        observed = query(SPI_GETCLIENTAREAANIMATION, 0, ctypes.byref(enabled), 0)
        result = self.report["motion"] = {"status": "unverified", "high_contrast": prefs["contrast"],
                                         "os_client_animation": bool(enabled.value) if observed else None}
        if not observed:
            result["reason"] = "Windows did not report the client-area animation preference"
            return
        reduced = not enabled.value or prefs["contrast"]
        result["mode"] = "reduced" if reduced else "animated"

        title = self.title
        px = title.px
        client_x, client_y = title.screen_point(0, 0)
        window_x, window_y, _, _ = title.bounds(self.frame)
        offset_x, offset_y = client_x - window_x, client_y - window_y
        center_y = px(40) + px(46) // 2
        edit = self.state()["address_edit_in_client"]
        address_x = edit["left"] + edit["width"] // 2
        edit_point = packed_point(address_x, edit["top"] + edit["height"] // 2)
        drag_gap = title.caption_gap()[0]
        unfocus_point = packed_point(drag_gap[0] - client_x, drag_gap[1] - client_y)

        def focus_address():
            self.command(WM_LBUTTONDOWN, 1, edit_point)
            self.command(WM_LBUTTONUP, 0, edit_point)

        def focused():
            return self.isolated.active_edit(self.thread, self.frame, self.edit)

        def focus_reset():
            self.command(WM_LBUTTONDOWN, 1, unfocus_point)
            self.smoke.wait("address edit to lose focus", lambda: not focused())

        hover_point = packed_point(px(25), center_y)
        cases = (
            ("back_hover", (px(13), center_y), lambda: self.command(WM_MOUSELEAVE),
             lambda: self.command(WM_MOUSEMOVE, 0, hover_point), lambda: True),
            ("address_focus", (address_x, center_y - px(34) // 2 - px(1)), focus_reset,
             focus_address, focused),
        )
        for name, (x, y), reset, trigger, settled in cases:
            entry = result[name] = {"status": "unverified", "attempts": []}
            for flags in (PW_RENDERFULLCONTENT, 0):
                def sample():
                    image = self.browser.capture(self.frame, flags, top_height=px(95))
                    cx, cy = x + offset_x, y + offset_y
                    if not 0 <= cx < image.width or not 0 <= cy < image.height:
                        raise SmokeFailure(f"{name} sampling point fell outside the frame capture")
                    return pixel(image, cx, cy)

                try:
                    reset()
                    time.sleep(0.15)
                    baseline = sample()
                    began = time.perf_counter()
                    trigger()
                    samples = []
                    while len(samples) < 12 and time.perf_counter() - began < 0.12:
                        rgb = sample()
                        samples.append([round(1000 * (time.perf_counter() - began), 2), rgb])
                        time.sleep(0.008)
                    time.sleep(0.15)
                    endpoint = sample()
                except (OSError, SmokeFailure) as error:
                    entry["attempts"].append({"flags": flags, "error": str(error)})
                    continue
                delta = tuple(end - base for base, end in zip(baseline, endpoint))
                denominator = sum(channel * channel for channel in delta)
                endpoint_observed = denominator >= 16 and bool(settled())
                intermediate_ms = None
                if endpoint_observed:
                    for elapsed_ms, rgb in samples:
                        progress = (
                            sum((c - base) * d for c, base, d in zip(rgb, baseline, delta)) / denominator
                        )
                        if 0.12 < progress < 0.88 and all(
                            abs(c - (base + progress * d)) <= 2 for c, base, d in zip(rgb, baseline, delta)
                        ):
                            intermediate_ms = elapsed_ms
                            break
                entry["attempts"].append({"flags": flags, "baseline": baseline, "samples": samples,
                                           "endpoint": endpoint, "endpoint_observed": endpoint_observed})
                immediate = (
                    endpoint_observed and samples and samples[0][0] <= 35
                    and all(rgb == endpoint for _, rgb in samples)
                )
                if reduced and immediate:
                    entry.update(status="verified", endpoint_ms=samples[0][0])
                    break
                if not reduced and intermediate_ms is not None:
                    entry.update(status="verified", intermediate_ms=intermediate_ms)
                    break
            if entry["status"] == "unverified":
                entry["reason"] = (
                    "Capture did not establish the settled color in the first sample within 35 ms"
                    if reduced else "Capture did not establish the settled state and an intermediate color"
                )
        after = w.BOOL()
        stable = (
            query(SPI_GETCLIENTAREAANIMATION, 0, ctypes.byref(after), 0)
            and after.value == enabled.value
            and windows_appearance(user)["contrast"] == prefs["contrast"]
        )
        if not stable:
            result["reason"] = "The Windows appearance preference changed during sampling"
        elif all(result[name]["status"] == "verified" for name, *_ in cases):
            result["status"] = "verified"
        self.command(WM_MOUSELEAVE)


def exercise(smoke, isolated, report, *, dpi_only):
    browser = smoke.browser
    setup = browser.dialog("Astra setup")
    isolated.window_thread(browser, setup)
    browser.click_task(setup, START_FRESH)
    (frame,) = smoke.wait("one Astra frame", lambda: smoke.window_count(1))
    smoke.blank_tab(frame)
    probe = FrameProbe(smoke, isolated, frame, report)
    if not dpi_only:
        probe.resize_bursts()
        probe.snap_hit_targets()
        probe.motion()
        probe.appearance()
        check_resize_viewports(probe)
    probe.monitor_dpi(check_secondary=not dpi_only)
    browser.post(frame, WM_CLOSE)
    assert_equal(browser.process.wait(timeout=smoke.args.timeout), 0, "Astra clean exit")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--dpi-only", action="store_true", help="check native scaling on existing displays")
    args = parser.parse_args()
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    if sys.platform != "win32" or not args.exe.is_file() or args.exe.name.lower() != "astra.exe":
        parser.error("Provide an existing Windows Astra executable")
    check_desktop()
    args.out.mkdir(parents=True, exist_ok=True)
    args.timeout = 4
    with args.exe.open("rb") as executable:
        checksum = hashlib.file_digest(executable, "sha256").hexdigest()
    report = {"executable": str(args.exe), "sha256": checksum, "status": "failed",
              "scope": "Owned frame and loopback pages on a non-input desktop. Snap hit testing at regular "
                       "and compact sizes, native minimum tracking size, DWM preference readback, physical DPI, "
                       "native resize, split viewports and sampled paint colors. On a move to a different DPI, "
                       "sample the New tab and Astra menu icons. Shell flyout presentation, composited outer "
                       "corners, desktop material appearance and compositor frame pacing are unverified."}
    if not args.dpi_only:
        report["window_corner_presentation"] = {
            "status": "unverified",
            "reason": "Composited outer corner pixels are outside the non-input desktop probe.",
        }
    if args.dpi_only:
        report["scope"] = ("Owned frame on a non-input desktop. Physical monitor DPI, native address height "
                           "and glyph advances during sizing, including the return to the original display.")
    try:
        with physical_pixels(), disposable_workspace() as workspace, loopback_fixture() as server:
            if not args.dpi_only:
                install_viewport_probe(server)
            isolated = IsolatedWheel()
            profile = workspace / "data"
            smoke = Smoke(args, profile, server)
            browser = FrameBrowser(args.exe, profile, args.out, server.server_port, args.timeout)
            try:
                smoke.browser = browser
                smoke.native = browser.native = isolated.native()
                exercise(smoke, isolated, report, dpi_only=args.dpi_only)
            finally:
                browser.cleanup()
        if args.dpi_only:
            mixed = report["dpi"]["mixed_dpi"]
            report["status"] = mixed["status"]
            print(f"mixed_dpi {mixed['status']}", flush=True)
        else:
            report["status"] = "completed_with_unverified_checks"
            for name in ("snap", "resize", "motion", "corner_preference", "mica_backdrop",
                         "window_corner_presentation", "split_resize", "dpi", "secondary_monitor"):
                print(f"{name} {report[name].get('status', report[name].get('hit_status'))}", flush=True)
    except (OSError, RuntimeError, subprocess.SubprocessError) as error:
        report["error"] = str(error)
        print(f"FAIL  {error}", file=sys.stderr)
    finally:
        (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    if report["status"] == "unverified":
        return 2
    return int(report["status"] == "failed")


if __name__ == "__main__":
    sys.exit(main())
