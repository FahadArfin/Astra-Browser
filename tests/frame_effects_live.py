"""Probe frame effects on an owned Astra window on the isolated test desktop."""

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

import snap_caption
from address_dpi_live import measure_address_dpi
from appearance_live import (
    AppearanceBrowser, MICA_CONTROL, WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE,
    capture as capture_appearance, geometry, windows_appearance,
)
from chrome_icon_probe import verify_chrome_icons
from frame_motion_samples import classify_transition, solid_color
from isolated_checks import check_desktop
from keyboard_nav import GuiThreadInfo
from monitor_dpi_live import PER_MONITOR_V2, read_viewport, reference_dpis
from monitor_window_states import SC_MAXIMIZE, check_window_states
from msaa_live import ROLE_MENU_BUTTON, client_for
from performance_settings import START_FRESH
from resize_viewports_live import check_resize_viewports, install_viewport_probe
from smoke import PW_RENDERFULLCONTENT, Smoke, SmokeFailure, WM_CLOSE, bind, loopback_fixture, win_error
from titlebar import BUTTON_HITS, HTCAPTION, HTCLIENT, HTMAXBUTTON, SC_RESTORE, TitleBar, VK_F11, WM_SYSCOMMAND, packed_point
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
    previous = switch(PER_MONITOR_V2)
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
            "placement_status": "unverified",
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
        result["restored_client_bounds"] = title.client_bounds()
        assert_equal(result["restored_client_bounds"], original, "Restored client bounds")
        result["resize_hits"] = title.resize_hits()

        def compact_layout():
            bounds = title.bounds(self.frame)
            left, top, right, bottom = bounds
            if (right - left, bottom - top) != size:
                return None
            client = title.client_bounds()
            if client != bounds:
                return None
            width = right - left
            y = title.px(20)
            caption_hits = {name: title.hit(point) for name, point in title.buttons().items()}
            if caption_hits != BUTTON_HITS:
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
                "client_bounds": client,
                "maximize_hit": caption_hits["maximize"],
                "caption_hits": caption_hits,
                "resize_hits": title.resize_hits(),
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
        snap_caption.check_snap_caption_boundaries(self, result)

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
            self.browser.close_settings(dialog)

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
            self.browser.close_settings(dialog)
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

    def monitor_dpi(self, *, check_secondary=True, check_viewport=False):
        user = self.isolated.user
        current = bind(user, "MonitorFromWindow", w.HANDLE, w.HWND, w.DWORD)
        context = bind(user, "GetWindowDpiAwarenessContext", w.HANDLE, w.HWND)
        awareness = bind(user, "AreDpiAwarenessContextsEqual", w.BOOL, w.HANDLE, w.HANDLE)
        assert_equal(bool(awareness(context(self.frame), PER_MONITOR_V2)), True,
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
        if origin not in monitors:
            raise SmokeFailure("The frame's monitor is absent from the Windows display enumeration")
        references = reference_dpis(user, monitors)
        transition = result["mixed_dpi"]
        transition["monitor_count"] = len(monitors)
        transition["references"] = [
            {"monitor_rect": bounds, "effective_dpi": references[monitor], "origin": monitor == origin}
            for monitor, bounds in monitors.items()
        ]
        assert_equal(initial, references[origin], "Astra DPI on the starting monitor against Windows")
        result["native_edit_height"] = edit_rect(self.smoke, self.frame, self.edit)["height"]
        assert_equal(result["native_edit_height"], self.title.px(22), "DPI-scaled native edit height")
        result["status"] = "verified"
        if check_viewport:
            result["initial_viewport"] = self.smoke.wait(
                f"loopback WebView physical viewport at {initial} DPI",
                lambda: read_viewport(self, initial),
            )
        previous_viewport = result.get("initial_viewport")

        def sample(monitor, row, *, settled):
            expected_dpi = references[monitor]

            def observe():
                self.browser.require_owned(self.frame)
                on_monitor = current(self.frame, 0) == monitor
                dpi = self.title.get_dpi(self.frame)
                stage = "settled" if settled else "sizing"
                observed = row[f"last_{stage}_observation"] = {"on_monitor": on_monitor, "dpi": dpi}
                if not on_monitor or dpi != expected_dpi:
                    return None
                self.title = TitleBar(self.smoke, self.frame)
                if self.title.dpi != expected_dpi:
                    return None
                observed["window_rect"] = self.title.bounds(self.frame)
                observed["edit_height"] = edit_rect(self.smoke, self.frame, self.edit)["height"]
                if observed["edit_height"] != self.title.px(22):
                    return None
                if settled:
                    observed["client_rect"] = self.title.client_bounds()
                    if observed["client_rect"] != observed["window_rect"]:
                        return None
                    observed["caption_hits"] = {name: self.title.hit(point)
                                                for name, point in self.title.buttons().items()}
                    if observed["caption_hits"] != BUTTON_HITS:
                        return None
                    observed["address_hit"] = self.title.verify_address(self.edit)
                return observed

            phase = "after sizing" if settled else "during sizing"
            return self.smoke.wait(f"frame and EDIT at Windows reference DPI {expected_dpi} {phase}", observe)

        if check_viewport:
            result["initial_layout"] = sample(origin, result, settled=True)
            with measure_address_dpi(self) as read_font:
                result["initial_layout"]["address_font"] = read_font()

        def move_and_read(monitor, row, bounds):
            nonlocal previous_viewport
            previous_dpi = self.title.dpi
            check_new_scale = check_viewport and references[monitor] != previous_dpi

            def viewport(phase, after_sequence):
                return self.smoke.wait(
                    f"fresh loopback WebView viewport at {references[monitor]} DPI {phase}",
                    lambda: read_viewport(self, references[monitor], after_sequence),
                )

            with measure_address_dpi(self) as read_font:
                self.command(WM_ENTERSIZEMOVE)
                try:
                    self.position(*bounds)
                    row.update(sample(monitor, row, settled=False))
                    row["address_font"] = read_font()
                    if check_new_scale:
                        row["sizing_viewport"] = viewport("during sizing", previous_viewport["sequence"])
                finally:
                    self.command(WM_EXITSIZEMOVE)
                row["settled"] = sample(monitor, row, settled=True)
                row["settled"]["address_font"] = read_font()
                assert_equal(row["settled"]["address_font"]["span_px"], row["address_font"]["span_px"],
                             "Native address glyph advances during and after sizing")
            if check_new_scale:
                row["viewport"] = viewport("after sizing", row["sizing_viewport"]["sequence"] - 1)
                previous_viewport = row["viewport"]

        x, y, right, bottom = original
        original_position = (x, y, right - x, bottom - y)
        observed_mixed_dpi = False

        for monitor, (left, top, right, bottom) in monitors.items():
            if monitor == origin:
                continue
            different_dpi = references[monitor] != references[origin]
            width, height = (right - left) * 3 // 4, (bottom - top) * 3 // 4
            move = {"monitor_rect": monitors[monitor], "expected_dpi": references[monitor]}
            transition["moves"].append(move)
            placed = (left + (right - left - width) // 2, top + (bottom - top - height) // 2, width, height)
            try:
                move_and_read(monitor, move, placed)
                if check_secondary:
                    if different_dpi and "chrome_icons" not in transition:
                        self.monitor_icons(transition)
                    check_window_states(self, monitor, secondary)
                returned = move["return_to_origin"] = {
                    "monitor_rect": monitors[origin], "expected_dpi": references[origin],
                }
                move_and_read(origin, returned, original_position)
                assert_equal(returned["address_font"]["span_px"], move["address_font"]["initial_span_px"],
                             "Address glyph advances restored on starting monitor")
                if different_dpi:
                    transition.setdefault("return_to_origin", returned)
            finally:
                if current(self.frame, 0) != origin:
                    self.position(*original_position)
            observed_mixed_dpi |= different_dpi
        if reference_dpis(user, monitors) != references:
            raise SmokeFailure("Windows effective DPI changed while measuring the monitor round trips")
        if observed_mixed_dpi:
            transition["status"] = "verified"
        else:
            transition["reason"] = "The isolated desktop has no second monitor with a different effective DPI"
            if check_secondary:
                transition["chrome_icons"] = {"status": "unverified", "reason": transition["reason"]}

    def motion(self, *, pointer=None):
        user = self.isolated.user
        prefs = windows_appearance(user)
        query = bind(user, "SystemParametersInfoW", w.BOOL, w.UINT, w.UINT, w.LPVOID, w.UINT)
        enabled = w.BOOL()
        observed = query(SPI_GETCLIENTAREAANIMATION, 0, ctypes.byref(enabled), 0)
        result = self.report["motion"] = {
            "status": "unverified",
            "high_contrast": prefs["contrast"],
            "os_client_animation": bool(enabled.value) if observed else None,
            "input": "Windows pointer movement on hosted foreground frame" if pointer else
                     "Owned-window messages on a non-input desktop",
        }
        if not observed:
            result["reason"] = "Windows did not report the client-area animation preference"
            return
        reduced = not enabled.value or prefs["contrast"]
        result["mode"] = "reduced" if reduced else "animated"

        title = self.title
        px = title.px
        state = self.smoke.wait("stable native frame and address geometry", self.state)
        client_x, client_y = title.screen_point(0, 0)
        offset_x, offset_y = state["client_origin_in_capture"]
        edit = state["address_edit_in_client"]
        address_x = edit["left"] + edit["width"] // 2
        address_y = edit["top"] + edit["height"] // 2
        edit_point = packed_point(address_x, address_y)
        address_screen = title.screen_point(address_x, address_y)
        gap_x, gap_y = state["caption_gap_in_capture"]
        unfocus_point = packed_point(gap_x - offset_x, gap_y - offset_y)

        def click(point):
            if pointer:
                # Start sampling without waiting for the UI thread to handle the click.
                self.browser.post(self.frame, WM_LBUTTONDOWN, 1, point)
                self.browser.post(self.frame, WM_LBUTTONUP, 0, point)
            else:
                self.command(WM_LBUTTONDOWN, 1, point)
                self.command(WM_LBUTTONUP, 0, point)

        def focus_target():
            info = GuiThreadInfo(size=ctypes.sizeof(GuiThreadInfo))
            if not self.isolated.gui(self.thread, ctypes.byref(info)):
                raise win_error("GetGUIThreadInfo for owned Astra frame")
            if pointer and info.active != self.frame:
                return None
            return None if info.capture or info.menu_owner or info.move_size else info.focus

        def focused():
            target = focus_target()
            if target not in (self.frame, self.edit):
                raise SmokeFailure("Native focus is outside the expected chrome targets")
            return target == self.edit

        # Use the menu's accessible bounds to locate its painted background
        # and the toolbar's top edge at the current DPI.
        border_y = address_y - px(34) // 2 - px(1)

        def measure(name, strips, enter, leave, active):
            points = [[(x + offset_x, y + offset_y) for x, y in strip] for strip in strips]
            capture = pointer.color_sampler(self, points) if pointer else nullcontext((None, None))
            with capture as (live_sample, diagnostics):
                self.measure_motion(result, name, points, enter, leave, reduced,
                                    active=active, live_sample=live_sample)
                if diagnostics is not None:
                    result[name]["capture_backend"] = diagnostics

        try:
            with client_for(self.smoke, self.frame) as client:
                menu = client.find(client.children(), "Astra menu", ROLE_MENU_BUTTON, prefix=True)
                left, top, width, height = client.location(menu)
            if height not in (px(30), px(34)) or width < px(20):
                raise SmokeFailure(f"Unexpected menu bounds {width} by {height} pixels")
            border_y = top - client_y - (px(1) if height == px(34) else 0)
            hover_x, hover_y = left + width // 2, top + height // 2
            hover_screen = (hover_x, hover_y)
            title.expect_hit("Astra menu client target", hover_screen, HTCLIENT)
            hover_point = packed_point(hover_x - client_x, hover_y - client_y)
            # The middle of either side clears the rounded corners and glyph.
            menu_strips = [
                [(column - client_x, hover_y + px(i) - client_y) for i in range(-2, 3)]
                for column in (left + width // 6, left + width - 1 - width // 6)
            ]

            def enter_menu():
                if pointer:
                    pointer.move_over(self, hover_screen, self.frame)
                else:
                    self.command(WM_MOUSEMOVE, 0, hover_point)

            def leave_menu():
                if pointer:
                    pointer.move_over(self, address_screen, self.edit)
                else:
                    self.command(WM_MOUSELEAVE)

            def over_menu():
                point = pointer.target_point(self)
                if point not in (hover_screen, address_screen):
                    raise SmokeFailure("The Windows pointer left the two owned chrome targets")
                return point == hover_screen

            try:
                measure("menu_hover", menu_strips, enter_menu, leave_menu, over_menu if pointer else None)
            finally:
                leave_menu()
        except (OSError, SmokeFailure) as error:
            result.setdefault("menu_hover", {"status": "unverified"}).update(
                status="unverified", reason=str(error),
            )

        # Account for fractional-scale rounding and address stroke alignment.
        # Every row is verified independently across the complete in/out cycle.
        address_strips = [
            [(address_x + px(i), y) for i in range(-2, 3)]
            for y in range(border_y - 2, border_y + 3)
        ]
        click(edit_point)
        self.smoke.wait("native address focus before timing", lambda: focus_target() == self.edit)
        measure("address_focus", address_strips, lambda: click(edit_point), lambda: click(unfocus_point), focused)
        after = w.BOOL()
        stable = (
            query(SPI_GETCLIENTAREAANIMATION, 0, ctypes.byref(after), 0)
            and after.value == enabled.value
            and windows_appearance(user)["contrast"] == prefs["contrast"]
        )
        if not stable:
            result["reason"] = "The Windows appearance preference changed during sampling"
        elif all(result[name]["status"] == "verified" for name in ("menu_hover", "address_focus")):
            result["status"] = "verified"

    def measure_motion(self, result, name, points, enter, leave, reduced, *, active=None, live_sample=None):
        capture_height = 1 + max(y for strip in points for _, y in strip)
        entry = result[name] = {
            "status": "unverified",
            "capture_source": "foreground screen pixels" if live_sample else "owned PrintWindow",
            "capture_strips_px": points,
            "attempts": [],
        }
        if live_sample and not reduced:
            # The first screen read can occupy several compositor intervals.
            # Retry at different phases while requiring every successful
            # attempt to show the full in/out cycle on one strip.
            plans = [(None, delay) for delay in (0, 12, 24, 36, 48, 16, 32, 44)]
        else:
            capture_flags = (None, None, None) if live_sample else (PW_RENDERFULLCONTENT, 0, PW_RENDERFULLCONTENT)
            plans = [(flags, 0) for flags in capture_flags]
        for flags, initial_delay_ms in plans:
            attempt = {"flags": flags}
            if live_sample:
                attempt["initial_capture_delay_ms"] = initial_delay_ms
            entry["attempts"].append(attempt)

            def sample():
                if live_sample:
                    return live_sample()
                image = self.browser.capture(self.frame, flags, top_height=capture_height)
                if not all(0 <= x < image.width and 0 <= y < image.height
                           for strip in points for x, y in strip):
                    raise SmokeFailure(f"{name} sampling strips fell outside the frame capture")
                return [solid_color([pixel(image, x, y) for x, y in strip]) for strip in points]

            def trace(action, expected_active):
                started_active = bool(active()) if active is not None else None
                baselines = [sample(), sample()]
                began = time.perf_counter()
                action()
                dispatch_ms = (time.perf_counter() - began) * 1000
                if initial_delay_ms > dispatch_ms:
                    time.sleep((initial_delay_ms - dispatch_ms) / 1000)
                samples = []
                capture_times = []
                # Astra's chrome fade lasts 100 ms. Poll through the endpoint
                # with enough slack to tolerate one delayed capture.
                while len(samples) < 30:
                    capturing = time.perf_counter()
                    colors = sample()
                    captured = time.perf_counter()
                    elapsed = 1000 * (captured - began)
                    capture_times.append(1000 * (captured - capturing))
                    samples.append([round(elapsed, 2), colors])
                    if elapsed >= 150:
                        break
                    if live_sample:
                        time.sleep(max(0, 0.008 - (time.perf_counter() - capturing)))
                    else:
                        time.sleep(0.006)
                endpoints = [sample()]
                if live_sample:
                    time.sleep(0.02)
                endpoints.append(sample())
                ended_active = bool(active()) if active is not None else None
                if active is not None and (started_active == expected_active or ended_active != expected_active):
                    raise SmokeFailure(f"{name} did not change to the requested native input state")
                sample_gaps = [after[0] - before[0] for before, after in zip(samples, samples[1:])]
                return {"baselines": baselines, "samples": samples, "endpoints": endpoints,
                        "active_before": started_active, "active_after": ended_active,
                        "dispatch_ms": round(dispatch_ms, 2),
                        "max_capture_ms": round(max(capture_times), 2),
                        "max_inter_sample_gap_ms": round(max(sample_gaps), 2) if sample_gaps else None}

            try:
                leave()
                time.sleep(0.15)
                attempt["enter"] = trace(enter, True)
                attempt["leave"] = trace(leave, False)
            except (OSError, SmokeFailure) as error:
                attempt["error"] = str(error)
                continue

            def classify(row, index):
                baselines = [colors[index] for colors in row["baselines"]]
                samples = [(stamp, colors[index]) for stamp, colors in row["samples"]]
                endpoints = [colors[index] for colors in row["endpoints"]]
                observation = classify_transition(baselines, samples, endpoints, reduced=reduced)
                if "reason" not in observation and samples[-1][1] != endpoints[0]:
                    return {"reason": "The sampled paint did not reach its settled endpoint"}
                return observation

            gain, loss = attempt["enter"], attempt["leave"]
            classifications = attempt["classifications"] = []
            for index in range(len(points)):
                enters = classify(gain, index)
                leaves = classify(loss, index)
                repeatable = (
                    gain["baselines"][0][index] == loss["endpoints"][0][index]
                    and gain["endpoints"][0][index] == loss["baselines"][0][index]
                )
                classifications.append({"enter": enters, "leave": leaves, "repeatable": repeatable})
                if repeatable and "reason" not in enters and "reason" not in leaves:
                    entry.update(status="verified", verified_strip=index, verified_attempt=len(entry["attempts"]) - 1)
                    return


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
    if dpi_only:
        smoke.navigate(frame, "one")
    probe.monitor_dpi(check_secondary=not dpi_only, check_viewport=dpi_only)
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
                       "and compact sizes, full restored client coverage, native minimum tracking size, "
                       "DWM preference readback, physical DPI, "
                       "native resize, split viewports and sampled paint colors. On a move to a different DPI, "
                       "sample the New tab and Astra menu icons. Shell flyout presentation, composited outer "
                       "corners, desktop material appearance and compositor frame pacing are unverified."}
    if not args.dpi_only:
        report["window_corner_presentation"] = {
            "status": "unverified",
            "reason": "Composited outer corner pixels are outside the non-input desktop probe.",
        }
    if args.dpi_only:
        report["scope"] = ("Owned frame on a non-input desktop. Independent Windows monitor DPI, native "
                           "address and caption layout, and loopback WebView scaling during and after sizing "
                           "across monitor round trips.")
    try:
        with physical_pixels(), disposable_workspace() as workspace, loopback_fixture() as server:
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
            hover = report["snap"]["caption_hover_rearm"]["status"]
            print(f"caption_hover_rearm {hover}", flush=True)
            if hover != "verified":
                report["status"] = "unverified"  # Preserve non-zero exit for a missing control.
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
