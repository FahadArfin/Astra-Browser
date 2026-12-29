"""Verify toolbar flyouts with owned Win32 messages on a disposable desktop.

Run with --exe and a fresh --out directory. Only the hosted workflow may opt in
to its input desktop. Every run uses a disposable profile and owned messages.
"""

import argparse
from contextlib import closing, contextmanager
import ctypes
from ctypes import wintypes as w
import hashlib
import json
from pathlib import Path
import sqlite3
import sys
import time
from types import SimpleNamespace

from caption_paint_live import fixture_environment, require_hosted_interface, wait_for_fixture
from frame_effects_live import physical_pixels
from isolated_desktop import run_on_desktop
from keyboard_nav import GuiThreadInfo, VK_ESCAPE
from msaa_live import ROLE_PAGE_TAB, ROLE_PUSH_BUTTON, client_for
from reduced_motion_live import preference
from site_efficiency import runner
from smoke import Capture, PW_RENDERFULLCONTENT, VK_CONTROL, WM_CLOSE, bind, loopback_fixture, win_error
from surfaces_live import BLANK, GW_OWNER, PW_CLIENTONLY, Review, wait_for
from titlebar import HTCLIENT, WM_LBUTTONDOWN, WM_LBUTTONUP, TitleBar, packed_point


TOOLS = {"Extensions": "Extensions · Off", "Bookmarks": "Bookmarks", "Downloads": "Downloads"}
ENABLED_EXTENSIONS = {"Extensions": "Extensions · None installed"}
GWL_STYLE, GWL_EXSTYLE = -16, -20
WS_POPUP, WS_EX_TOOLWINDOW, WS_EX_APPWINDOW = 0x80000000, 0x80, 0x40000
WS_EX_LAYERED, LWA_ALPHA = 0x80000, 0x0002
COMPLEXREGION = 3
SWP_NOACTIVATE, SWP_ASYNCWINDOWPOS = 0x0010, 0x4000
MOTION_POLL = 0.004
MOTION_TIMEOUT = 0.60


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def contains(bounds, point):
    x, y, width, height = bounds
    return x <= point[0] < x + width and y <= point[1] < y + height


def client_crop(image, width, height):
    require(0 < width <= image.width and 0 < height <= image.height,
            "PrintWindow did not cover the flyout client area")
    stride = image.width * 4
    return Capture(width, height, b"".join(
        image.pixels[row * stride:row * stride + width * 4] for row in range(height)
    ))


def composite(frame, flyout, x, y, spans):
    require(0 <= x <= frame.width - flyout.width and 0 <= y <= frame.height - flyout.height,
            "The flyout client escaped the owned frame capture")
    pixels = bytearray(frame.pixels)
    for row, (left, right) in enumerate(spans):
        destination = ((y + row) * frame.width + x + left) * 4
        source = (row * flyout.width + left) * 4
        count = (right - left) * 4
        pixels[destination:destination + count] = flyout.pixels[source:source + count]
    return Capture(frame.width, frame.height, bytes(pixels))


class ToolbarProbe(Review):
    def __init__(self, job, frame, out):
        super().__init__(job, frame, out, {})
        self.context = SimpleNamespace(browser=self.browser, native=self.browser.native)
        self.title = TitleBar(self.context, frame)
        user = ctypes.WinDLL("user32", use_last_error=True)
        gdi = ctypes.WinDLL("gdi32", use_last_error=True)
        self.user = user
        self.preferences = preference(user)
        self.animates = self.preferences["animation_effects"] and not self.preferences["high_contrast"]
        self.enabled = bind(user, "IsWindowEnabled", w.BOOL, w.HWND)
        self.is_child = bind(user, "IsChild", w.BOOL, w.HWND, w.HWND)
        self.to_client = bind(user, "ScreenToClient", w.BOOL, w.HWND, ctypes.POINTER(w.POINT))
        self.to_screen = bind(user, "ClientToScreen", w.BOOL, w.HWND, ctypes.POINTER(w.POINT))
        self.position_window = bind(user, "SetWindowPos", w.BOOL, w.HWND, w.HWND,
                                    ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_int, w.UINT)
        self.get_layered_attributes = bind(user, "GetLayeredWindowAttributes", w.BOOL, w.HWND,
                                           ctypes.POINTER(w.DWORD), ctypes.POINTER(ctypes.c_ubyte),
                                           ctypes.POINTER(w.DWORD))
        self.get_region = bind(user, "GetWindowRgn", ctypes.c_int, w.HWND, w.HANDLE)
        self.new_region = bind(gdi, "CreateRectRgn", w.HANDLE, ctypes.c_int, ctypes.c_int,
                               ctypes.c_int, ctypes.c_int)
        self.in_region = bind(gdi, "PtInRegion", w.BOOL, w.HANDLE, ctypes.c_int, ctypes.c_int)

    @contextmanager
    def window_region(self, hwnd):
        self.browser.require_owned(hwnd)
        region = self.new_region(0, 0, 0, 0)
        if not region:
            raise win_error("CreateRectRgn for the owned flyout")
        try:
            yield region, self.get_region(hwnd, region)
        finally:
            self.browser.native.delete_object(region)

    def verify_region(self, hwnd, width, height):
        with self.window_region(hwnd) as (region, kind):
            if self.preferences["high_contrast"]:
                require(kind == 0, "The high contrast flyout has a custom window region")
                return "native_rectangular"
            require(kind == COMPLEXREGION, "The flyout does not have a rounded window region")
            corners = [(x, y) for x in (0, width - 1) for y in (0, height - 1)]
            edges = [(width // 2, 0), (width // 2, height - 1),
                     (0, height // 2), (width - 1, height // 2)]
            require(not any(self.in_region(region, *point) for point in corners)
                    and all(self.in_region(region, *point) for point in edges),
                    "The flyout region does not clip all corners while retaining the straight edges")
            return "rounded_corners"

    def clipped_rows(self, hwnd, client):
        x, y, width, height = client
        left, top, _, _ = self.api.bounds(hwnd)
        offset_x, offset_y = x - left, y - top
        with self.window_region(hwnd) as (region, kind):
            if kind == 0:
                return [(0, width)] * height
            require(kind == COMPLEXREGION, "Unexpected flyout capture region")
            spans = []
            for row in range(height):
                start, end = 0, width
                test_y = row + offset_y
                # A rounded rectangle has a single contiguous span per scanline.
                while start < end and not self.in_region(region, start + offset_x, test_y):
                    start += 1
                while start < end and not self.in_region(region, end - 1 + offset_x, test_y):
                    end -= 1
                spans.append((start, end))
            return spans

    def work_area(self):
        self.browser.require_owned(self.frame)
        monitor = self.api.monitor_from_window(self.frame, 2)  # MONITOR_DEFAULTTONEAREST
        info = runner.MonitorInfo(size=ctypes.sizeof(runner.MonitorInfo))
        if not monitor or not self.api.get_monitor_info(monitor, ctypes.byref(info)):
            raise win_error("Read owner monitor work area")
        work = info.work
        return work.left, work.top, work.right, work.bottom

    def placements(self):
        left, top, right, bottom = self.work_area()
        px = self.title.px
        width = min(px(1240), right - left - px(96))
        height = min(px(760), bottom - top - px(80))
        require(width >= px(830) and height >= px(500),
                "The test monitor work area is too small for all toolbar icons and both positions")
        return {
            "initial": (left + px(16), top + px(12), width, height),
            "moved": (left + px(72), top + px(48), width, height),
        }

    def place(self, expected):
        self.browser.require_owned(self.frame)
        if not self.position_window(self.frame, None, *expected, SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS):
            raise win_error("SetWindowPos for the disposable window")
        wait_for("settled owner bounds", lambda: self.api.bounds(self.frame) == expected)

    def button(self, name):
        with client_for(self.context, self.frame) as client:
            button = client.find(client.children(), name, ROLE_PUSH_BUTTON)
            return client.location(button)

    def click(self, hwnd, screen_point):
        self.browser.require_owned(hwnd)
        point = w.POINT(*screen_point)
        if not self.to_client(hwnd, ctypes.byref(point)):
            raise win_error("Translate owned mouse target to client coordinates")
        position = packed_point(point.x, point.y)
        self.browser.post(hwnd, WM_LBUTTONDOWN, 1, position)
        self.browser.post(hwnd, WM_LBUTTONUP, 0, position)

    def click_icon(self, name, bounds):
        x, y, width, height = bounds
        point = x + width // 2, y + height // 2
        self.title.expect_hit(name, point, HTCLIENT)
        self.click(self.frame, point)

    def motion_sample(self, hwnd, started):
        if not self.api.visible(hwnd) or self.api.pid(hwnd) != self.browser.job.process.pid:
            return None
        bounds = self.api.bounds(hwnd)
        if not bounds:
            return None
        layered = bool(self.api.get_style(hwnd, GWL_EXSTYLE) & WS_EX_LAYERED)
        alpha, flags = ctypes.c_ubyte(255), w.DWORD()
        opacity = 255
        if layered:
            ready = self.get_layered_attributes(hwnd, None, ctypes.byref(alpha), ctypes.byref(flags))
            opacity = alpha.value if ready and flags.value & LWA_ALPHA else None
        return {"elapsed_ms": round((time.perf_counter() - started) * 1000, 2),
                "bounds": bounds, "layered": layered, "opacity": opacity}

    def settle_opening(self, hwnd, name, started, samples):
        last = None

        def settled():
            nonlocal last
            sample = self.motion_sample(hwnd, started)
            if not sample or sample["opacity"] is None or sample["layered"] != self.animates:
                return None
            state = sample["opacity"], sample["bounds"]
            if state != last:
                samples.append(sample)
                last = state
                return None
            return sample if sample["opacity"] == 255 else None

        final = runner.wait_for(settled, MOTION_TIMEOUT, MOTION_POLL)
        require(final, f"{name} did not settle at full opacity with the expected layered style")
        first = samples[0]
        if self.animates:
            opacities = [sample["opacity"] for sample in samples]
            require(len(set(opacities)) >= 4 and first["opacity"] < 128 and opacities == sorted(opacities),
                    f"{name} did not visibly fade in to full opacity")
            require(all(sample["bounds"] == final["bounds"] for sample in samples),
                    f"{name} shifted position during the fade")
        else:
            require(len(samples) == 1, f"{name} moved before settling with animation effects suppressed")
        return final["bounds"]

    def open_flyout(self, name, expected_title, anchor, result):
        started = time.perf_counter()
        self.click_icon(name, anchor)
        hwnd = runner.wait_for(lambda: self.dialog(name), 12, MOTION_POLL)
        require(hwnd, f"Timed out waiting for the frame-owned {name} flyout")
        self.browser.require_owned(hwnd)
        samples = result["opening_samples"] = []
        bounds = self.settle_opening(hwnd, name, started, samples)
        require(bounds and all(0 < size <= 4096 for size in bounds[2:]),
                f"Invalid bounds for the {name} flyout")
        self.browser.require_owned(self.frame)
        style = self.api.get_style(hwnd, GWL_STYLE)
        exstyle = self.api.get_style(hwnd, GWL_EXSTYLE)
        owner_enabled = bool(self.enabled(self.frame))
        owner_matches = self.api.get_window(hwnd, GW_OWNER) == self.frame
        matching = [window for window in self.windows() if self.api.class_name(window) == "#32770"
                    and self.api.title(window).startswith(name)]
        result.update(anchor=anchor, bounds=bounds, title=self.api.title(hwnd),
                      owner_matches=owner_matches, owner_enabled=owner_enabled,
                      popup=bool(style & WS_POPUP), tool_window=bool(exstyle & WS_EX_TOOLWINDOW),
                      app_window=bool(exstyle & WS_EX_APPWINDOW), matching_dialogs=len(matching),
                      layered=bool(exstyle & WS_EX_LAYERED))
        require(owner_enabled and owner_matches and style & WS_POPUP,
                f"{name} did not open as a modeless popup owned by the clicked window")
        require(matching == [hwnd], f"{name} opened an unexpected additional top-level dialog")
        require(exstyle & WS_EX_TOOLWINDOW and not exstyle & WS_EX_APPWINDOW,
                f"{name} has styles that allow an independent taskbar button")
        require(result["layered"] == self.animates,
                f"{name} changed its layered style after reaching full opacity")
        require(result["title"] == expected_title,
                f"{name} opened {result['title']!r}, expected {expected_title!r}")
        result["region"] = self.verify_region(hwnd, *bounds[2:])

        x, y, width, height = bounds
        anchor_left, anchor_top, anchor_width, anchor_height = anchor
        work_left, work_top, work_right, work_bottom = self.work_area()
        # All three panels share the page edge and toolbar baseline regardless of button.
        owner_x, owner_y, owner_width, _ = self.api.bounds(self.frame)
        margin = self.title.px(8)
        require(width == self.title.px(360), f"{name} has unexpected panel width {width}")
        aligned = owner_x + owner_width - self.title.px(4) - width
        expected_x = max(work_left + margin, min(work_right - margin - width, aligned))
        expected_y = owner_y + self.title.px(40) + self.title.px(46)
        result.update(expected_origin=(expected_x, expected_y), gap_below_anchor=y - anchor_top - anchor_height,
                      right_edge_delta=x + width - anchor_left - anchor_width)
        require((x, y) == (expected_x, expected_y),
                f"{name} opened at {(x, y)}, expected {(expected_x, expected_y)}")
        require(x >= work_left and y >= work_top and x + width <= work_right and y + height <= work_bottom,
                f"{name} escaped the owner monitor work area")
        return hwnd

    def escape(self, hwnd):
        info = GuiThreadInfo(size=ctypes.sizeof(GuiThreadInfo))
        focus_within = bool(self.gui(self.thread, ctypes.byref(info)) and info.focus
                            and (info.focus == hwnd or self.is_child(hwnd, info.focus)))
        # The popup HWND also reaches the dialog's keyboard message path when
        # the dialog has no focused control.
        target = info.focus if focus_within else hwnd
        self.browser.stroke(target, VK_ESCAPE, True)
        return "focused_popup_control" if focus_within else "popup_window"

    def sample_dismissal(self, hwnd, result, *, can_fade, interrupt=None):
        started = time.perf_counter()
        samples = result["samples"] = []
        interrupted_at = None
        samples_at_interrupt = 0

        def closed():
            nonlocal interrupted_at, samples_at_interrupt
            sample = self.motion_sample(hwnd, started)
            if not sample:
                return not self.api.visible(hwnd)
            opacity = sample["opacity"]
            if opacity is None:
                return False
            if not samples or opacity != samples[-1]["opacity"]:
                samples.append(sample)
            if interrupt is not None and interrupted_at is None and 100 <= opacity < 255:
                interrupted_at = time.perf_counter()
                samples_at_interrupt = len(samples)
                result["opacity_at_subsequent_press"] = opacity
                interrupt()
            return False

        require(runner.wait_for(closed, MOTION_TIMEOUT, MOTION_POLL), "The flyout did not dismiss promptly")
        ended = time.perf_counter()
        result["dismissed_ms"] = round((ended - started) * 1000, 2)
        opacities = [sample["opacity"] for sample in samples]
        if not can_fade or not self.animates:
            require(all(opacity == 255 for opacity in opacities), "An immediate dismissal faded the flyout")
            result["transition"] = "immediate"
            return
        if all(opacity == 255 for opacity in opacities):
            result["transition"] = "fade_not_sampled"
            return
        require(opacities == sorted(opacities, reverse=True), "Flyout opacity increased during dismissal")
        result["transition"] = "fade_observed"
        if interrupted_at is not None:
            result["subsequent_press_to_dismissed_ms"] = round((ended - interrupted_at) * 1000, 2)
            require(len(samples) - samples_at_interrupt <= 1,
                    "The flyout continued fading after another control received a press")

    def tabs(self, frame):
        with client_for(self.context, frame) as client:
            return sum(client.integer(13, "accRole", child) == ROLE_PAGE_TAB for child in client.children())

    def observe_pages(self, sentinel):
        return [(self.browser.state(frame), self.tabs(frame)) for frame in (self.frame, sentinel)]

    def check_dismissed(self, name, sentinel, pages):
        # A toggle must remain closed after the full click pair is processed.
        settled_at = None

        def settled():
            nonlocal settled_at
            if self.dialog(name):
                settled_at = None
                return False
            if settled_at is None:
                settled_at = time.monotonic() + 0.30
            return time.monotonic() >= settled_at

        wait_for(f"{name} to remain closed", settled)
        require(self.enabled(self.frame), f"{name} left the owner disabled")
        require(self.observe_pages(sentinel) == pages,
                f"Dismissing {name} changed the page or tabs in the owner or companion window")

    def snapshot(self, hwnd, name, filename):
        def client_bounds(window):
            self.browser.require_owned(window)
            rect, point = w.RECT(), w.POINT()
            if not self.get_client(window, ctypes.byref(rect)) or not self.to_screen(window, ctypes.byref(point)):
                raise win_error("Read owned client bounds for capture")
            require(0 < rect.right <= 4096 and 0 < rect.bottom <= 4096, "Invalid capture size")
            return point.x, point.y, rect.right, rect.bottom

        require(self.dialog(name) == hwnd, f"{name} was lost before capture")
        owner = client_bounds(self.frame)
        popup = client_bounds(hwnd)
        spans = self.clipped_rows(hwnd, popup)
        owner_image = self.pixels(self.frame, *owner[2:])
        popup_image = client_crop(self.browser.capture(hwnd, PW_CLIENTONLY | PW_RENDERFULLCONTENT), *popup[2:])
        require(self.dialog(name) == hwnd and owner == client_bounds(self.frame) and popup == client_bounds(hwnd),
                f"{name} moved or closed during capture")
        require(len(set(owner_image.samples())) >= 3 and len(set(popup_image.samples())) >= 3,
                f"Owned window captures did not render the {name} controls")
        picture = composite(owner_image, popup_image, popup[0] - owner[0], popup[1] - owner[1], spans)
        picture.save(self.out / filename)
        return {"file": filename, "size": [picture.width, picture.height],
                "method": "Owned client GetDC/BitBlt with region-clipped owned client PrintWindow",
                "region_clipped_pixels": popup[2] * popup[3] - sum(right - left for left, right in spans)}

    def run(self, sentinel, report, tools):
        wait_for("the native New Tab page", lambda: self.browser.state(self.frame) == BLANK)
        pages = self.observe_pages(sentinel)
        require(pages[0] == (BLANK, 1) and pages[1][1] == 1, "Unexpected disposable tab counts")
        companion_title = TitleBar(self.context, sentinel)
        outside = companion_title.screen_point(companion_title.px(12), companion_title.px(140))
        companion_title.expect_hit("companion chrome", outside, HTCLIENT)
        report["companion_bounds"] = self.api.bounds(sentinel)
        report["outside_click_point"] = outside
        report["windows_preferences"] = self.preferences

        for position, bounds in self.placements().items():
            self.place(bounds)
            phase = report["positions"][position] = {"owner_bounds": bounds, "flyouts": {}}
            for name, expected_title in tools.items():
                anchor = self.button(name)
                result = phase["flyouts"][name] = {}
                hwnd = self.open_flyout(name, expected_title, anchor, result)
                require(self.observe_pages(sentinel) == pages, f"Opening {name} changed the page or tabs")
                if position == "initial":
                    try:
                        stem = name.lower() if tools == TOOLS else "extensions-enabled"
                        report["captures"][name] = self.snapshot(hwnd, name, f"toolbar-{stem}.png")
                    except (OSError, RuntimeError) as error:
                        report["captures"][name] = {"error": str(error)}
                    result["escape_target"] = self.escape(hwnd)
                    dismissal = result["escape_motion"] = {}
                    self.sample_dismissal(hwnd, dismissal, can_fade=True)
                    self.check_dismissed(name, sentinel, pages)
                    result["escape"] = "passed"
                else:
                    self.click_icon(name, anchor)
                    dismissal = result["toggle_motion"] = {}
                    self.sample_dismissal(hwnd, dismissal, can_fade=True)
                    self.check_dismissed(name, sentinel, pages)
                    result["toggle"] = "passed"

                    hwnd = self.open_flyout(name, expected_title, anchor, {})
                    require(not contains(self.api.bounds(hwnd), outside), "Companion click overlaps the flyout")
                    self.click(sentinel, outside)
                    dismissal = result["outside_click_motion"] = {}
                    self.sample_dismissal(hwnd, dismissal, can_fade=False)
                    self.check_dismissed(name, sentinel, pages)
                    result["outside_click"] = "passed"

                    if self.animates:
                        hwnd = self.open_flyout(name, expected_title, anchor, {})
                        self.escape(hwnd)
                        dismissal = result["escape_followed_by_press"] = {}
                        self.sample_dismissal(hwnd, dismissal, can_fade=True,
                                              interrupt=lambda: self.click(sentinel, outside))
                        self.check_dismissed(name, sentinel, pages)

        require(preference(self.user) == self.preferences, "Windows motion or contrast settings changed during the test")


def run_browser(argv, env, out, desktop, report, tools):
    with physical_pixels(), loopback_fixture() as server, runner.Job(
        runner.Windows(), argv, fixture_environment(env, server), desktop=desktop
    ) as job:
        frame = wait_for("the owned browser frame", lambda: job.main_window("Astra"))
        probe = ToolbarProbe(job, frame, out)
        wait_for("the original New Tab page", lambda: probe.browser.state(frame) == BLANK)
        probe.browser.key(frame, ord("N"), VK_CONTROL)
        sentinel = wait_for("a second owned browser frame", lambda: next(
            (other for other in job.browser_windows("Astra", job.pids()) if other != frame), None
        ))
        wait_for("the companion New Tab page", lambda: probe.browser.state(sentinel) == BLANK)
        job.astra_navigate(sentinel, server.url("one"))
        wait_for_fixture(probe.browser, sentinel, server, "the companion fixture to load", require_ready=True)
        with server.lock:
            requests = server.documents.copy()
        report["dpi"] = probe.title.dpi
        probe.run(sentinel, report, tools)
        with server.lock:
            require(server.documents == requests, "The companion page loaded a new fixture document")
        report["companion_page_unchanged"] = True
        probe.browser.post(sentinel, WM_CLOSE)
        wait_for("the companion frame to close", lambda: not probe.browser.owns(sentinel))
        report["graceful_exit"] = job.graceful_exit("Astra")
        require(report["graceful_exit"], "The disposable browser did not exit gracefully")


def enable_extensions(profile):
    database = (profile / "profiles" / "Default" / "session.sqlite3").resolve(strict=True)
    require(database.is_relative_to(profile), "The settings database escaped the disposable profile")
    settings_row = "WHERE kind=0 AND owner=0 AND position=0"
    with closing(sqlite3.connect(f"{database.as_uri()}?mode=rw", uri=True)) as db, db:
        row = db.execute(f"SELECT payload FROM session_rows {settings_row}").fetchone()
        require(row is not None, "The disposable profile did not save settings")
        settings = json.loads(row[0])
        settings["extensions"] = True
        db.execute(f"UPDATE session_rows SET payload=? {settings_row}", (json.dumps(settings),))


def run(exe, out, desktop, report):
    candidate = runner.Browser("Astra", exe, report["sha256"][:16])
    runner.verify_profile_policy(candidate)
    profile = runner.disposable_profile()
    try:
        argv, env = runner.browser_command(candidate, profile, (), "fresh")
        run_browser(argv, env, out, desktop, report, TOOLS)
        enable_extensions(profile)
        report["extensions_enabled"] = {"positions": {}, "captures": {}}
        run_browser(argv, env, out, desktop, report["extensions_enabled"], ENABLED_EXTENSIONS)
    finally:
        report["profile_removed"] = runner.remove_profile(profile)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--hosted-display", action="store_true",
                        help="Use the input desktop of the verified GitHub Actions candidate VM")
    args = parser.parse_args()
    exe = args.exe.resolve()
    if sys.platform != "win32" or exe.name.lower() != "astra.exe" or not exe.is_file():
        parser.error("Provide an existing Windows Astra executable")
    out = args.out.resolve()
    out.mkdir(parents=True, exist_ok=False)
    with exe.open("rb") as executable:
        report = {"sha256": hashlib.file_digest(executable, "sha256").hexdigest(), "status": "failed",
                  "desktop": "isolated_non_input", "clicks": "owned WM_LBUTTONDOWN/UP at native control coordinates",
                  "taskbar": "Win32 owner and extended styles", "positions": {}, "captures": {}}
    try:
        if args.hosted_display:
            require_hosted_interface(exe, report["sha256"])
            report["desktop"] = "hosted_input"
            run(exe, out, None, report)
        else:
            run_on_desktop(lambda desktop: run(exe, out, desktop, report))
        if report.get("profile_removed"):
            report["status"] = "passed"
    except (OSError, RuntimeError, sqlite3.Error) as error:
        report["error"] = str(error)
    result = out / "report.json"
    result.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(result, report["status"])
    return int(report["status"] != "passed")


if __name__ == "__main__":
    raise SystemExit(main())
