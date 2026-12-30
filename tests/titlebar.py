"""Verify Astra's integrated Win32 title bar with a disposable browser profile."""

import argparse
import ctypes
from ctypes import wintypes
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from hosted_gestures import loopback_webview, verify_candidate
from smoke import VK_CONTROL, Smoke, SmokeFailure, bind, loopback_fixture, win_error


WM_NCHITTEST = 0x0084
WM_NCLBUTTONDOWN = 0x00A1
WM_NCLBUTTONUP = 0x00A2
WM_NCLBUTTONDBLCLK = 0x00A3
WM_SYSCOMMAND = 0x0112
WM_LBUTTONDOWN = 0x0201
WM_LBUTTONUP = 0x0202
SC_RESTORE = 0xF120
VK_F11 = 0x7A
HTCLIENT = 1
HTCAPTION = 2
HTMINBUTTON = 8
HTMAXBUTTON = 9
HTLEFT = 10
HTRIGHT = 11
HTTOP = 12
HTTOPLEFT = 13
HTTOPRIGHT = 14
HTBOTTOM = 15
HTBOTTOMLEFT = 16
HTBOTTOMRIGHT = 17
HTCLOSE = 20
BUTTON_HITS = {"close": HTCLOSE, "maximize": HTMAXBUTTON, "minimize": HTMINBUTTON}
TAB_ROW_DIP = 40
START_SIZE = (1280, 800)


def packed_point(x, y):
    if not (-32768 <= x <= 32767 and -32768 <= y <= 32767):
        raise SmokeFailure(
            f"Point {(x, y)} is outside a Win32 mouse message's coordinate range"
        )
    return ctypes.c_int32((x & 0xFFFF) | ((y & 0xFFFF) << 16)).value


class TitleBar:
    def __init__(self, smoke, frame):
        self.smoke = smoke
        self.browser = smoke.browser
        self.frame = frame
        self.native = smoke.native
        user32 = ctypes.WinDLL("user32", use_last_error=True)
        hwnd = wintypes.HWND
        self.client_rect = bind(
            user32, "GetClientRect", wintypes.BOOL, hwnd, ctypes.POINTER(wintypes.RECT)
        )
        self.client_to_screen = bind(
            user32,
            "ClientToScreen",
            wintypes.BOOL,
            hwnd,
            ctypes.POINTER(wintypes.POINT),
        )
        self.get_dpi = bind(user32, "GetDpiForWindow", wintypes.UINT, hwnd)
        self.is_zoomed = bind(user32, "IsZoomed", wintypes.BOOL, hwnd)
        self.is_iconic = bind(user32, "IsIconic", wintypes.BOOL, hwnd)
        self.browser.require_owned(frame)
        self.dpi = self.get_dpi(frame)
        if not self.dpi:
            raise win_error("GetDpiForWindow")

    def px(self, dip):
        return (dip * self.dpi + 48) // 96

    def bounds(self, hwnd):
        self.browser.require_owned(hwnd)
        rect = wintypes.RECT()
        if not self.native.window_rect(hwnd, ctypes.byref(rect)):
            raise win_error("GetWindowRect")
        return rect.left, rect.top, rect.right, rect.bottom

    def read_client_rect(self):
        self.browser.require_owned(self.frame)
        rect = wintypes.RECT()
        if not self.client_rect(self.frame, ctypes.byref(rect)):
            raise win_error("GetClientRect")
        return rect

    def client_width(self):
        rect = self.read_client_rect()
        return rect.right - rect.left

    def client_bounds(self):
        rect = self.read_client_rect()
        return (*self.screen_point(rect.left, rect.top), *self.screen_point(rect.right, rect.bottom))

    def screen_point(self, x, y):
        self.browser.require_owned(self.frame)
        point = wintypes.POINT(x, y)
        if not self.client_to_screen(self.frame, ctypes.byref(point)):
            raise win_error("ClientToScreen")
        return point.x, point.y

    def hit(self, screen_point):
        self.browser.require_owned(self.frame)
        result = ctypes.c_size_t()
        ctypes.set_last_error(0)
        if not self.native.send_timeout(
            self.frame,
            WM_NCHITTEST,
            0,
            packed_point(*screen_point),
            0x23,
            750,
            ctypes.byref(result),
        ):
            raise win_error("WM_NCHITTEST")
        return ctypes.c_ssize_t(result.value).value

    def expect_hit(self, name, screen_point, expected):
        actual = self.hit(screen_point)
        if actual != expected:
            raise SmokeFailure(
                f"{name} at {screen_point} returned hit {actual}, expected {expected}"
            )
        return actual

    def caption_button_width(self, width):
        if width < self.px(425):
            return min(self.px(36), width // 3)
        if width < self.px(600):
            return self.px(40)
        return self.px(46)

    def buttons(self):
        width = self.client_width()
        button = self.caption_button_width(width)
        return {
            name: self.screen_point(
                width - button * (index + 1) + button // 2,
                self.px(TAB_ROW_DIP // 2),
            )
            for index, name in enumerate(BUTTON_HITS)
        }

    def caption_hits(self, *, fullscreen=False):
        return {
            name: self.expect_hit(
                name, point, HTCLIENT if fullscreen else BUTTON_HITS[name]
            )
            for name, point in self.buttons().items()
        }

    def caption_click(self, name, *, captured=False):
        point = self.buttons()[name]
        hit = self.expect_hit(name, point, BUTTON_HITS[name])
        self.browser.post(self.frame, WM_NCLBUTTONDOWN, hit, packed_point(*point))
        if captured:
            left, top = self.screen_point(0, 0)
            client = packed_point(point[0] - left, point[1] - top)
            self.browser.post(self.frame, WM_LBUTTONUP, 0, client)
        else:
            self.browser.post(self.frame, WM_NCLBUTTONUP, hit, packed_point(*point))

    def double_click_caption(self, point):
        self.expect_hit("caption double-click", point, HTCAPTION)
        self.browser.post(
            self.frame, WM_NCLBUTTONDBLCLK, HTCAPTION, packed_point(*point)
        )

    def client_click(self, name, x, y):
        self.expect_hit(name, self.screen_point(x, y), HTCLIENT)
        self.browser.post(self.frame, WM_LBUTTONDOWN, 1, packed_point(x, y))
        self.browser.post(self.frame, WM_LBUTTONUP, 0, packed_point(x, y))

    def resize_hits(self):
        left, top, right, bottom = self.bounds(self.frame)
        middle_x, middle_y = (left + right) // 2, (top + bottom) // 2
        points = {
            "top left": ((left + 1, top + 1), HTTOPLEFT),
            "top": ((middle_x, top + 1), HTTOP),
            "top right": ((right - 2, top + 1), HTTOPRIGHT),
            "left": ((left + 1, middle_y), HTLEFT),
            "right": ((right - 2, middle_y), HTRIGHT),
            "bottom left": ((left + 1, bottom - 2), HTBOTTOMLEFT),
            "bottom": ((middle_x, bottom - 2), HTBOTTOM),
            "bottom right": ((right - 2, bottom - 2), HTBOTTOMRIGHT),
        }
        return {
            name: self.expect_hit(name, point, expected)
            for name, (point, expected) in points.items()
        }

    def caption_gap(self):
        width = self.client_width()
        end = width - self.caption_button_width(width) * len(BUTTON_HITS)
        previous = None
        for x in range(self.px(360), end, self.px(8)):
            point = self.screen_point(x, self.px(TAB_ROW_DIP // 2))
            if self.hit(point) == HTCAPTION:
                if previous is not None:
                    return [previous, point]
                previous = point
            else:
                previous = None
        raise SmokeFailure(
            "No contiguous draggable caption gap was found between the tabs and caption buttons"
        )

    def caption_margin(self):
        width = self.client_width()
        end = width - self.caption_button_width(width) * len(BUTTON_HITS)
        return self.screen_point(end - self.px(2), self.px(TAB_ROW_DIP // 2))

    def verify_address(self, edit):
        if self.browser.address(self.frame) != edit or not self.native.visible(edit):
            raise SmokeFailure("The original native address edit is hidden or missing")
        left, top, right, bottom = self.bounds(edit)
        return self.expect_hit(
            "native address edit", ((left + right) // 2, (top + bottom) // 2), HTCLIENT
        )

    def restored(self, bounds):
        self.browser.require_owned(self.frame)
        return (
            not self.is_zoomed(self.frame)
            and not self.is_iconic(self.frame)
            and self.bounds(self.frame) == bounds
        )

    def wait_restored(self, bounds):
        self.smoke.wait(
            f"the restored frame and full client bounds {bounds}",
            lambda: self.restored(bounds) and self.client_bounds() == bounds,
        )

    def tab_strip(self):
        # Fresh horizontal chrome has one tab at the maximum regular width.
        height = self.px(TAB_ROW_DIP) - self.px(2) - self.px(6)
        first = self.px(6)
        y = self.px(TAB_ROW_DIP // 2)
        self.client_click("new tab button", first + self.px(236) + height // 2, y)
        self.smoke.blank_tab(self.frame)
        self.client_click("first tab", first + self.px(30), y)
        self.smoke.page(self.frame, "one")


def run(smoke, report):
    smoke.start(restore=False)
    (frame,) = smoke.wait(
        "one Astra frame with a native edit", lambda: smoke.window_count(1)
    )
    title = TitleBar(smoke, frame)
    original = title.bounds(frame)
    left, top, right, bottom = original
    actual = (right - left, bottom - top)
    if actual != START_SIZE or not title.restored(original):
        raise SmokeFailure(
            f"Expected a restored 1280×800 frame. Observed {actual} at {title.dpi} DPI."
        )
    report["dpi"] = title.dpi
    report["restored_bounds"] = original
    report["client_bounds"] = title.client_bounds()
    report["client_origin"] = report["client_bounds"][:2]
    if report["client_bounds"] != original:
        raise SmokeFailure(
            f"The restored client bounds {report['client_bounds']} differ from the frame bounds {original}"
        )
    report["caption_hits"] = title.caption_hits()
    report["resize_hits"] = title.resize_hits()
    report["caption_gap_screen_points"] = title.caption_gap()
    smoke.passed("Restored caption buttons, drag gap, and eight native resize edges")

    edit = smoke.browser.address(frame)
    smoke.blank_tab(frame)
    title.verify_address(edit)
    smoke.navigate(frame, "one")

    title.double_click_caption(title.caption_gap()[0])
    smoke.blank_tab(frame)
    title.wait_restored(original)
    smoke.browser.key(frame, ord("W"), VK_CONTROL)
    smoke.page(frame, "one")
    smoke.passed("Double-click the empty tab strip to open one new tab")

    title.tab_strip()
    smoke.screenshot(frame, "titlebar-restored.png", "one")
    smoke.passed("Native address navigation and client-area new-tab and tab clicks")

    title.caption_click("maximize")
    smoke.wait(
        "nonclient maximize button to maximize the frame",
        lambda: title.is_zoomed(frame),
    )
    report["maximized_bounds"] = title.bounds(frame)
    smoke.screenshot(frame, "titlebar-maximized.png", "one")
    title.caption_click("maximize")
    title.wait_restored(original)
    smoke.passed("Maximize and restore through the nonclient caption button")

    title.double_click_caption(title.caption_margin())
    smoke.wait("caption double-click to maximize", lambda: title.is_zoomed(frame))
    title.double_click_caption(title.caption_margin())
    title.wait_restored(original)
    smoke.passed("Double-click caption space outside the tab strip to maximize and restore")

    title.caption_click("minimize", captured=True)
    smoke.wait(
        "nonclient minimize button to make the frame iconic",
        lambda: title.is_iconic(frame),
    )
    smoke.browser.post(frame, WM_SYSCOMMAND, SC_RESTORE)
    title.wait_restored(original)
    title.verify_address(edit)
    smoke.passed(
        "Minimize through the nonclient caption button and restore through the owned frame"
    )

    smoke.browser.key(frame, VK_F11)
    smoke.wait(
        "fullscreen to hide the native address edit",
        lambda: not smoke.native.visible(edit),
    )
    report["fullscreen_hits"] = title.caption_hits(fullscreen=True)
    smoke.screenshot(frame, "titlebar-fullscreen.png", "one")
    smoke.browser.key(frame, VK_F11)
    smoke.wait(
        "fullscreen exit to restore the native address edit",
        lambda: smoke.native.visible(edit),
    )
    title.wait_restored(original)
    title.caption_hits()
    title.verify_address(edit)
    smoke.passed(
        "F11 hides caption controls and restores their hit targets and prior bounds"
    )

    title.caption_click("close")
    code = smoke.browser.process.wait(timeout=smoke.args.timeout)
    if code != 0:
        raise SmokeFailure(f"Nonclient close exited with code {code}")
    smoke.passed("Nonclient close shut down only the owned Astra process")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--timeout", type=float, default=12)
    parser.add_argument("--hosted-display", action="store_true")
    args = parser.parse_args()
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    if (
        sys.platform != "win32"
        or not args.exe.is_file()
        or not 0 < args.timeout < float("inf")
    ):
        parser.error("Provide a Windows Astra executable and a finite positive timeout")
    args.out.mkdir(parents=True, exist_ok=True)
    with args.exe.open("rb") as executable:
        report = {
            "executable": str(args.exe),
            "sha256": hashlib.file_digest(executable, "sha256").hexdigest(),
        }
    if args.hosted_display:
        verify_candidate(args.exe, report["sha256"])
        report["desktop"] = "hosted_input"
    with tempfile.TemporaryDirectory(
        prefix="astra-titlebar-", ignore_cleanup_errors=True
    ) as profile:
        with loopback_fixture() as server, loopback_webview(server, args.hosted_display):
            smoke = Smoke(args, Path(profile).resolve(), server)
            report.update(checks=smoke.checks, screenshots=smoke.captures)
            try:
                run(smoke, report)
            except (OSError, SmokeFailure, subprocess.SubprocessError) as error:
                report.update(status="failed", error=str(error))
                print(f"FAIL  {error}", file=sys.stderr)
            else:
                report["status"] = "passed"
            finally:
                if smoke.browser:
                    smoke.browser.cleanup()
                if args.hosted_display:
                    with server.lock:
                        report["fixture"] = {"requests": sum(server.documents.values()),
                                             "ready": sum(server.ready.values())}
    (args.out / "titlebar-result.json").write_text(
        json.dumps(report, indent=2) + "\n", encoding="utf-8"
    )
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
