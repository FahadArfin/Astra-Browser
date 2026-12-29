"""Check the native Astra tab preview on an interactive Windows desktop.

    python -B tests/preview_hover.py --exe target/release/astra.exe --out out/preview-hover

Use --menu to exercise Show preview from the tab's context menu. For the hover
check, keep the cursor stationary over an unobstructed part of the desktop.
"""

import argparse
import ctypes
from ctypes import wintypes
import hashlib
import json
from pathlib import Path
import re
import sqlite3
import subprocess
import sys
import time

from performance_settings import (
    PERFORMANCE_CHECKBOXES,
    START_FRESH,
    SettingsBrowser,
)
from smoke import (
    PAGES,
    PW_RENDERFULLCONTENT,
    SmokeFailure,
    VK_CONTROL,
    VK_SHIFT,
    WM_CLOSE,
    WM_GETTEXT,
    bind,
    loopback_fixture,
    win_error,
)
from tabflows import (
    VK_ESCAPE,
    VK_TAB,
    WM_CHAR,
    WM_CONTEXTMENU,
    WM_MOUSEMOVE,
    mouse_coordinates,
)
from wizard import BM_CLICK, assert_equal, disposable_workspace, read_session


TIMEOUT = 5
WM_MOUSELEAVE = 0x02A3
GW_OWNER = 4
KEEP_SIZE_ORDER_ACTIVATION = 0x0015  # SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE


def pixels(dip, dpi):
    return (dip * dpi + 48) // 96



def preview_counters(report):
    pattern = r"Native tab preview +Direct2D hardware submissions ([0-9]+) · GDI fallbacks ([0-9]+)"
    matches = [match for line in report.splitlines() if (match := re.fullmatch(pattern, line))]
    if len(matches) != 1:
        raise SmokeFailure("The GPU report must identify one native preview painter")
    return tuple(map(int, matches[0].groups()))


def assert_preview_renderer(before, after, renderer):
    submissions, fallbacks = (end - start for start, end in zip(before, after))
    expected = submissions > 0 if renderer == "hardware" else submissions == 0
    if not expected or fallbacks != 0:
        raise SmokeFailure(
            f"Expected {renderer} preview paint, observed {submissions} new hardware "
            f"submissions and {fallbacks} new fallbacks"
        )
    return {"hardware_submissions": submissions, "gdi_fallbacks": fallbacks}


class PreviewBrowser(SettingsBrowser):
    def __init__(self, exe, profile, out, port):
        u = ctypes.WinDLL("user32", use_last_error=True)
        hwnd, point = wintypes.HWND, wintypes.POINT
        boolean, integer, uint = wintypes.BOOL, ctypes.c_int, wintypes.UINT
        self.get_dpi = bind(u, "GetDpiForWindow", uint, hwnd)
        gdi = ctypes.WinDLL("gdi32", use_last_error=True)
        dc = wintypes.HDC
        self.screen_dc = bind(u, "GetDC", dc, hwnd)
        self.release_screen_dc = bind(u, "ReleaseDC", integer, hwnd, dc)
        self.screen_pixel = bind(gdi, "GetPixel", wintypes.DWORD, dc, integer, integer)
        self.client_rect = bind(
            u, "GetClientRect", boolean, hwnd, ctypes.POINTER(wintypes.RECT)
        )
        self.to_screen = bind(u, "ClientToScreen", boolean, hwnd, ctypes.POINTER(point))
        self.cursor_pos = bind(u, "GetCursorPos", boolean, ctypes.POINTER(point))
        self.window_from_point = bind(u, "WindowFromPoint", hwnd, point)
        self.foreground = bind(u, "GetForegroundWindow", hwnd)
        self.get_window = bind(u, "GetWindow", hwnd, hwnd, uint)
        self.move_window = bind(
            u,
            "SetWindowPos",
            boolean,
            hwnd,
            hwnd,
            integer,
            integer,
            integer,
            integer,
            uint,
        )
        super().__init__(exe, profile, out, port, TIMEOUT)

    def rect(self, hwnd, *, client=False):
        self.require_owned(hwnd)
        bounds = wintypes.RECT()
        get_rect = self.client_rect if client else self.native.window_rect
        if not get_rect(hwnd, ctypes.byref(bounds)):
            raise win_error(get_rect.__name__)
        return bounds

    def position(self, frame, x, y):
        self.require_owned(frame)
        if not self.move_window(frame, None, x, y, 0, 0, KEEP_SIZE_ORDER_ACTIVATION):
            raise win_error("SetWindowPos")

    def cursor(self):
        point = wintypes.POINT()
        if not self.cursor_pos(ctypes.byref(point)):
            raise win_error("GetCursorPos")
        return point

    def target(self, frame):
        bounds = self.rect(frame, client=True)
        dpi = self.get_dpi(frame)
        if not dpi:
            raise win_error("GetDpiForWindow")

        def px(dip):
            return pixels(dip, dpi)

        # The fresh profile has regular horizontal tabs in the default workspace.
        width = bounds.right - bounds.left
        caption_button = px(36 if width < px(425) else 40 if width < px(600) else 46)
        strip = width - 3 * caption_button - px(4)
        top, bottom = px(6), px(40) - px(2)
        button = bottom - top
        slot = button + px(3)
        left = px(6) + slot
        if strip >= px(500):
            left += button + px(8)
        grip = px(58 if strip >= px(460) else 32)
        available = strip - px(6) - button - left - slot - grip
        if available < 2 * px(120):
            raise SmokeFailure(
                "The disposable frame is too narrow to show both horizontal tabs"
            )
        step = min(available // 2, px(236))
        client = (left + step + (step - px(3)) // 2, (top + bottom) // 2)
        screen = wintypes.POINT(*client)
        if not self.to_screen(frame, ctypes.byref(screen)):
            raise win_error("ClientToScreen")
        return client, screen

    def align(self, frame):
        self.require_owned(frame)
        self.wait(
            "the disposable frame to become foreground",
            lambda: self.foreground() == frame,
        )

        def align_to_cursor():
            client, screen = self.target(frame)
            cursor = self.cursor()
            if (cursor.x, cursor.y) == (screen.x, screen.y):
                return client if self.window_from_point(cursor) == frame else None
            bounds = self.rect(frame)
            self.position(
                frame,
                bounds.left + cursor.x - screen.x,
                bounds.top + cursor.y - screen.y,
            )
            return None

        self.wait("the second tab beneath the stationary cursor", align_to_cursor)

    def hover(self, frame):
        client = self.aligned_target(frame)
        self.scalar(frame, WM_MOUSELEAVE)
        self.scalar(frame, WM_MOUSEMOVE, 0, mouse_coordinates(client))

    def aligned_target(self, frame):
        client, screen = self.target(frame)
        cursor = self.cursor()
        if (
            (cursor.x, cursor.y) != (screen.x, screen.y)
            or self.window_from_point(cursor) != frame
            or self.foreground() != frame
        ):
            raise SmokeFailure(
                f"Hover lost alignment. Cursor drift {cursor.x - screen.x}, {cursor.y - screen.y}. Owned hit {self.window_from_point(cursor) == frame}. Foreground {self.foreground() == frame}"
            )
        return client

    def popup(self, frame):
        return next(
            (
                hwnd
                for hwnd in self.owned_windows()
                if self.class_of(hwnd) == "AstraTabPreview"
                and self.get_window(hwnd, GW_OWNER) == frame
            ),
            None,
        )

    def visible_thumbnail(self, hwnd):
        bounds = self.rect(hwnd, client=True)
        # Sample only the middle of the fixture's thumbnail inside its owned
        # popup. The desktop DC observes its presented pixels, not WM_PRINTCLIENT.
        center = wintypes.POINT(bounds.right // 2, bounds.bottom * 3 // 5)
        if not self.to_screen(hwnd, ctypes.byref(center)):
            raise win_error("ClientToScreen")
        dc = self.screen_dc(None)
        if not dc:
            raise win_error("GetDC")
        try:
            return [
                self.screen_pixel(dc, center.x + dx, center.y + dy)
                for dy in (-8, 0, 8)
                for dx in (-8, 0, 8)
            ]
        finally:
            self.release_screen_dc(None, dc)

    def request_menu_preview(self, frame):
        _, screen = self.target(frame)
        self.post(frame, WM_CONTEXTMENU, frame, mouse_coordinates((screen.x, screen.y)))
        menu = self.wait(
            "the owned tab context menu",
            lambda: next(
                (
                    hwnd
                    for hwnd in self.owned_windows()
                    if self.class_of(hwnd) == "#32768"
                ),
                None,
            ),
        )
        self.post(menu, WM_CHAR, ord("e"), 1)  # Show pr&eview
        return menu

    def close_menu(self, menu):
        if self.owns(menu) and self.native.visible(menu):
            self.key(menu, VK_ESCAPE)


def verify(browser, fixture, profile, out, evidence, use_menu, visible_renderer):
    browser.click_task(browser.dialog("Astra setup"), START_FRESH)
    frame = browser.wait(
        "native address edit",
        lambda: next(
            (hwnd for hwnd in browser.frames() if browser.address(hwnd)), None
        ),
    )
    if visible_renderer:
        expected_mode = "Performance" if visible_renderer == "hardware" else "Balanced"
        dialog = browser.performance()
        if browser.preferences(dialog)["mode"] != expected_mode:
            browser.set_mode(dialog, expected_mode)
            browser.save_settings(dialog)
        else:
            browser.close_settings(dialog)
        evidence["performance_mode"] = expected_mode
    one = ("Astra Fixture One \u2014 Astra", fixture.url("one"))
    two = ("Astra Fixture Two \u2014 Astra", fixture.url("two"))

    def load(page, state):
        browser.navigate(frame, state[1])
        browser.wait(
            f"the painted {page} fixture",
            lambda: fixture.beacons(page) and browser.state(frame) == state,
        )

    if use_menu:
        # Chromium throttles fully occluded surfaces. Keep only the owned
        # disposable frame visible during painting, without activating it.
        browser.require_owned(frame)
        if not browser.move_window(frame, -1, 0, 0, 0, 0, 0x13):
            raise win_error("Show owned test frame")
    load("one", one)
    browser.key(frame, ord("T"), VK_CONTROL)
    browser.wait(
        "the new empty tab",
        lambda: browser.state(frame) == ("New tab \u2014 Astra", ""),
    )
    load("two", two)
    time.sleep(0.25)
    # Open diagnostics on the loaded tab before switching. This also tests
    # that closing a native modal dialog preserves the active tab/viewport.
    if use_menu:
        browser.key(frame, ord("G"), VK_CONTROL, VK_SHIFT)
        dialog = browser.dialog("GPU and memory")
        evidence["memory_on_second"] = browser.edit_text(
            browser.control(dialog, 100)
        ).splitlines()[:6]
        browser.post(dialog, WM_CLOSE)
        browser.wait(
            "GPU report to close", lambda: dialog not in browser.owned_windows()
        )
    time.sleep(0.2)
    browser.key(frame, VK_TAB, VK_CONTROL)
    browser.wait("the first tab to become active", lambda: browser.state(frame) == one)

    original = None
    menu = None
    if use_menu:
        # Let tab two's compositor capture finish before entering the menu loop.
        time.sleep(0.4)
        browser.key(frame, ord("G"), VK_CONTROL, VK_SHIFT)
        info = browser.dialog("GPU and memory")
        summary = browser.edit_text(browser.control(info, 100))
        evidence["memory_before_preview"] = summary.splitlines()[:6]
        if visible_renderer:
            counters_before = preview_counters(summary)
        browser.post(info, WM_CLOSE)
        browser.wait(
            "memory dialog closing", lambda: info not in browser.owned_windows()
        )
        menu = browser.request_menu_preview(frame)
    else:
        original = browser.rect(frame)
        browser.align(frame)
        browser.hover(frame)
    title = f"Astra Fixture Two\nhttp://127.0.0.1:{fixture.server_port}"
    last_hover = time.monotonic()

    def painted_popup():
        nonlocal last_hover
        hwnd = browser.popup(frame)
        if not hwnd:
            if not use_menu and time.monotonic() - last_hover >= 0.8:
                browser.align(frame)
                browser.hover(frame)
                last_hover = time.monotonic()
            return None
        caption = ctypes.create_unicode_buffer(512)
        browser.send(hwnd, WM_GETTEXT, len(caption), caption)
        lines = caption.value.splitlines()
        assert_equal(lines[:2], title.splitlines(), "Native preview title and origin")
        assert_equal(len(lines), 3, "Native preview caption lines")
        memory = lines[2]
        dpi = min(768, max(96, browser.get_dpi(hwnd)))
        bounds = browser.rect(hwnd)
        width, height = bounds.right - bounds.left, bounds.bottom - bounds.top
        evidence["observed_popup"] = {
            "title": title,
            "size": [width, height],
            "dpi": dpi,
            "memory": memory,
        }

        expected = (
            pixels(304, dpi) + 2,
            sum(pixels(dip, dpi) for dip in (31, 18, 19, 9, 158, 12)) + 2,
        )
        if (width, height) != expected:
            # A text-only popup can precede the asynchronous thumbnail cache.
            if not use_menu:
                browser.hover(frame)
                last_hover = time.monotonic()
            return None
        if visible_renderer:
            pixels_on_screen = browser.visible_thumbnail(hwnd)
            expected_rgb = PAGES["two"]
            matched = sum(
                sample != 0xFFFFFFFF and all(
                    abs(((sample >> (8 * channel)) & 255) - wanted) <= 8
                    for channel, wanted in enumerate(expected_rgb)
                )
                for sample in pixels_on_screen
            )
            evidence["visible_thumbnail_pixels"] = {"matching": matched, "sampled": 9}
            if matched < 8:
                return None
        image = browser.capture(hwnd, PW_RENDERFULLCONTENT)
        assert_equal(
            (image.width, image.height), expected, "Native preview capture size"
        )
        if not image.contains(PAGES["two"]) or memory == "Renderer RAM · Measuring…":
            return None
        if not re.fullmatch(r"Renderer RAM · (?:Shared|[0-9]+\.[0-9] MiB)", memory):
            raise SmokeFailure(f"No renderer RAM reading for the live fixture: {memory!r}")
        return hwnd, image

    screenshot = "preview-menu.png" if use_menu else "preview-hover.png"
    try:
        hwnd, image = browser.wait(
            "a full-size preview showing the second fixture's pixels", painted_popup
        )
    finally:
        if menu:
            browser.close_menu(menu)
    image.save(out / screenshot)
    evidence["screenshot"] = screenshot
    evidence["fixture_rgb"] = PAGES["two"]
    assert_equal(browser.state(frame), one, "Selected tab while preview is open")

    if use_menu:
        browser.require_owned(frame)
        if not browser.move_window(frame, -2, 0, 0, 0, 0, 0x13):
            raise win_error("Restore owned frame order")
        browser.post(hwnd, WM_CLOSE)
        browser.wait("the preview popup to close", lambda: not browser.popup(frame))
        if visible_renderer:
            browser.key(frame, ord("G"), VK_CONTROL, VK_SHIFT)
            info = browser.dialog("GPU and memory")
            counters_after = preview_counters(browser.edit_text(browser.control(info, 100)))
            evidence["preview_renderer_delta"] = assert_preview_renderer(
                counters_before, counters_after, visible_renderer
            )
            browser.post(info, WM_CLOSE)
            browser.wait("memory dialog closing", lambda: info not in browser.owned_windows())
    else:
        browser.scalar(frame, WM_MOUSELEAVE)
        browser.position(frame, original.left, original.top)
    dialog = browser.performance()
    checkbox = browser.control(dialog, PERFORMANCE_CHECKBOXES["tab_previews"])
    assert_equal(
        browser.checkbox_state(checkbox), True, "Default Show tab previews setting"
    )
    browser.post(checkbox, BM_CLICK)
    browser.wait(
        "Show tab previews to be unchecked",
        lambda: not browser.checkbox_state(checkbox),
    )
    browser.save_settings(dialog)
    database = profile / "profiles" / "Default" / "session.sqlite3"

    def previews_disabled():
        rows = read_session(database)
        return rows and rows[0].get((0, 0, 0), {}).get("tab_previews") is False

    browser.wait("the disabled preview setting to be saved", previews_disabled)
    if use_menu:
        menu = browser.request_menu_preview(frame)
    else:
        browser.align(frame)
        browser.hover(frame)
    start = time.monotonic()
    try:
        while time.monotonic() - start < 1.25:
            browser.ensure_running()
            if browser.popup(frame):
                raise SmokeFailure(
                    "A native preview appeared with Show tab previews unchecked"
                )
            if not use_menu:
                browser.aligned_target(frame)
            time.sleep(0.07)
        if use_menu:
            assert_equal(
                menu in browser.owned_windows(), True, "Preview mnemonic ignored"
            )
    finally:
        if use_menu:
            browser.close_menu(menu)
            browser.wait(
                "the tab menu to close", lambda: menu not in browser.owned_windows()
            )
    assert_equal(browser.state(frame), one, "Selected tab after the suppressed preview")
    evidence["disabled_observation_seconds"] = round(time.monotonic() - start, 3)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument(
        "--menu", action="store_true", help="invoke the native tab context menu"
    )
    parser.add_argument(
        "--visible-renderer", choices=("hardware", "gdi"),
        help="require on-screen thumbnail pixels and the expected renderer counters",
    )
    args = parser.parse_args()
    if args.visible_renderer and not args.menu:
        parser.error("--visible-renderer requires --menu to keep the fixture frame visible")
    exe, out = args.exe.resolve(), args.out.resolve()
    if sys.platform != "win32" or not exe.is_file():
        parser.error(
            "Run on an interactive Windows desktop with an existing Astra executable"
        )
    out.mkdir(parents=True, exist_ok=True)
    with exe.open("rb") as executable:
        report = {
            "executable": str(exe),
            "sha256": hashlib.file_digest(executable, "sha256").hexdigest(),
            "invocation": "menu" if args.menu else "hover",
        }
    try:
        with disposable_workspace() as workspace, loopback_fixture() as fixture:
            profile = workspace / "data"
            browser = PreviewBrowser(exe, profile, out, fixture.server_port)
            try:
                verify(browser, fixture, profile, out, report, args.menu, args.visible_renderer)
            finally:
                browser.cleanup()
        report["status"] = "passed"
    except (OSError, SmokeFailure, sqlite3.Error, subprocess.SubprocessError) as error:
        report.update(status="failed", failure=str(error))
    result = json.dumps(report, indent=2)
    (out / "results.json").write_text(result + "\n", encoding="utf-8")
    print(result)
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
