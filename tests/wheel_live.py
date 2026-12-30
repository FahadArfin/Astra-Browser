"""Check WebView2 sub-detent scrolling with native input or isolated Win32 messages."""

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

from keyboard_nav import GuiThreadInfo
from smoke import (
    Browser,
    FixtureHandler,
    Native,
    SmokeFailure,
    VK_CONTROL,
    WM_CLOSE,
    bind,
    loopback_fixture,
    win_error,
)


GA_ROOT = 2
MOUSEEVENTF_WHEEL = 0x0800
SPI_GETMOUSEWHEELROUTING = 0x201C
WM_MOUSEWHEEL = 0x020A
FULL_WHEEL_DELTA = -120
PRECISION_WHEEL_DELTA = FULL_WHEEL_DELTA // 4
UOI_NAME = 2
UOI_IO = 6
CWP_SKIPINVISIBLE = 0x0001
CWP_SKIPDISABLED = 0x0002
WEBVIEW_HOST_CLASS = "Chrome_WidgetWin_0"
WEBVIEW_RENDER_CLASS = "Chrome_RenderWidgetHostHWND"

PAGE = b"""<!doctype html><meta charset="utf-8"><title>Astra wheel fixture</title>
<style>body{min-height:5000px;background:repeating-linear-gradient(#fff,#ddd 100px)}</style>
<p>Native wheel fixture</p><script>
let wheelCount = 0;
addEventListener('wheel', event => {
  const delta = Math.round(event.deltaY);
  if (!event.isTrusted || delta <= 0 || wheelCount >= 2) return;
  const probe = wheelCount++ ? 'wheel-reference' : 'wheel';
  navigator.sendBeacon(`/probe/${probe}/${delta}`);
}, {passive: true});
addEventListener('scroll', () => {
  const position = Math.round(scrollY);
  if (position > 0) navigator.sendBeacon(`/probe/scroll/${position}`);
}, {passive: true, once: true});
addEventListener('load', () => navigator.sendBeacon(`/probe/ready/${Math.round(scrollY)}`));
</script>"""


class WheelFixture(FixtureHandler):
    def do_POST(self):
        parts = self.path.split("/")
        if (
            len(parts) != 4
            or parts[1] != "probe"
            or parts[2] not in {"ready", "wheel", "wheel-reference", "scroll"}
            or len(parts[3]) > 6
            or not parts[3].isascii()
            or not parts[3].isdigit()
        ):
            self.send_error(404)
            return
        with self.server.lock:
            self.server.samples.setdefault(parts[2], int(parts[3]))
        self.send_response(204)
        self.send_header("Cache-Control", "no-store")
        self.end_headers()


class MouseInput(ctypes.Structure):
    _fields_ = [
        ("dx", w.LONG),
        ("dy", w.LONG),
        ("mouse_data", w.DWORD),
        ("flags", w.DWORD),
        ("time", w.DWORD),
        ("extra", ctypes.c_size_t),
    ]


class Input(ctypes.Structure):
    # MOUSEINPUT is the largest and most strictly aligned member of INPUT's union.
    _fields_ = [("kind", w.DWORD), ("mouse", MouseInput)]


class WheelInput:
    def __init__(self):
        user = ctypes.WinDLL("user32.dll", use_last_error=True)
        self.foreground = bind(user, "GetForegroundWindow", w.HWND)
        self.activate = bind(user, "SetForegroundWindow", w.BOOL, w.HWND)
        self.gui = bind(
            user, "GetGUIThreadInfo", w.BOOL, w.DWORD, ctypes.POINTER(GuiThreadInfo)
        )
        self.point = bind(user, "GetCursorPos", w.BOOL, ctypes.POINTER(w.POINT))
        self.move = bind(user, "SetCursorPos", w.BOOL, ctypes.c_int, ctypes.c_int)
        self.hit = bind(user, "WindowFromPoint", w.HWND, w.POINT)
        self.root = bind(user, "GetAncestor", w.HWND, w.HWND, w.UINT)
        self.send = bind(
            user, "SendInput", w.UINT, w.UINT, ctypes.POINTER(Input), ctypes.c_int
        )
        self.system_parameter = bind(
            user, "SystemParametersInfoW", w.BOOL, w.UINT, w.UINT, w.LPVOID, w.UINT
        )

    def cursor(self):
        point = w.POINT()
        if not self.point(ctypes.byref(point)):
            raise win_error("GetCursorPos")
        return point.x, point.y

    def active_edit(self, frame, edit):
        info = GuiThreadInfo(size=ctypes.sizeof(GuiThreadInfo))
        return (
            self.foreground() == frame
            and self.gui(0, ctypes.byref(info))
            and info.active == frame
            and info.focus == edit
            and not info.capture
            and not info.menu_owner
            and not info.move_size
        )

    def mode(self):
        mode = w.DWORD()
        if self.system_parameter(SPI_GETMOUSEWHEELROUTING, 0, ctypes.byref(mode), 0):
            return {0: "focus", 1: "hybrid", 2: "hover"}.get(mode.value, "unknown")
        return "unknown"


class IsolatedWheel:
    def __init__(self):
        self.desktop = os.environ.get("ASTRA_DIAGNOSTIC_DESKTOP", "")
        if not self.desktop.startswith("AstraTest"):
            raise SmokeFailure("Launch --isolated-desktop through the Astra desktop runner")
        self.user = ctypes.WinDLL("user32.dll", use_last_error=True)
        user = self.user
        kernel = ctypes.WinDLL("kernel32.dll", use_last_error=True)
        self.current_thread = bind(kernel, "GetCurrentThreadId", w.DWORD)
        self.thread_desktop = bind(user, "GetThreadDesktop", w.HANDLE, w.DWORD)
        self.object_info = bind(
            user, "GetUserObjectInformationW", w.BOOL, w.HANDLE, ctypes.c_int,
            w.LPVOID, w.DWORD, ctypes.POINTER(w.DWORD),
        )
        self.gui = bind(
            user, "GetGUIThreadInfo", w.BOOL, w.DWORD, ctypes.POINTER(GuiThreadInfo)
        )
        self.client_rect = bind(user, "GetClientRect", w.BOOL, w.HWND, ctypes.POINTER(w.RECT))
        self.to_screen = bind(user, "ClientToScreen", w.BOOL, w.HWND, ctypes.POINTER(w.POINT))
        self.to_client = bind(user, "ScreenToClient", w.BOOL, w.HWND, ctypes.POINTER(w.POINT))
        self.child_at = bind(user, "ChildWindowFromPointEx", w.HWND, w.HWND, w.POINT, w.UINT)
        self.require_desktop(self.current_thread())

    def require_desktop(self, thread):
        desktop = self.thread_desktop(thread)
        if not desktop:
            raise win_error("GetThreadDesktop")
        name = ctypes.create_unicode_buffer(256)
        if not self.object_info(desktop, UOI_NAME, name, ctypes.sizeof(name), None):
            raise win_error("GetUserObjectInformationW(UOI_NAME)")
        if name.value != self.desktop:
            raise SmokeFailure("The test or target is outside the requested Astra desktop")
        receiving_input = w.BOOL()
        if not self.object_info(
            desktop, UOI_IO, ctypes.byref(receiving_input), ctypes.sizeof(receiving_input), None
        ):
            raise win_error("GetUserObjectInformationW(UOI_IO)")
        if receiving_input.value:
            raise SmokeFailure("The Astra test desktop is receiving user input")
        return desktop

    def native(self):
        native = Native()
        desktop = self.require_desktop(self.current_thread())
        enum_desktop_windows = bind(
            self.user, "EnumDesktopWindows", w.BOOL, w.HANDLE, native.enumerator, w.LPARAM
        )

        def enum_windows(callback, parameter):
            ctypes.set_last_error(0)
            if not enum_desktop_windows(desktop, callback, parameter) and ctypes.get_last_error():
                raise win_error("EnumDesktopWindows")
            # A fresh desktop can return FALSE and leave last error clear until
            # Astra creates its first window. The frame poll can then retry.
            return True

        native.enum_windows = enum_windows
        return native

    def window_thread(self, browser, window):
        thread = browser.native.window_pid(window, None)
        if not thread:
            raise win_error("GetWindowThreadProcessId")
        self.require_desktop(thread)
        return thread

    def active_edit(self, thread, frame, edit):
        info = GuiThreadInfo(size=ctypes.sizeof(GuiThreadInfo))
        return (
            self.gui(thread, ctypes.byref(info))
            and info.active in (None, frame)
            and info.focus == edit
            and not info.capture
            and not info.menu_owner
            and not info.move_size
        )

    def child_at_screen_point(self, parent, screen):
        client = w.POINT(screen.x, screen.y)
        if not self.to_client(parent, ctypes.byref(client)):
            raise win_error("ScreenToClient")
        # The WebView render widget can use WS_EX_TRANSPARENT and still handle wheel.
        return self.child_at(parent, client, CWP_SKIPINVISIBLE | CWP_SKIPDISABLED)

    def target(self, browser, frame):
        browser.require_owned(frame)
        host = None
        while host := browser.native.find_child(frame, host, WEBVIEW_HOST_CLASS, None):
            if browser.owns(host) and browser.native.visible(host):
                break
        else:
            return None

        bounds = w.RECT()
        if not self.client_rect(host, ctypes.byref(bounds)):
            raise win_error("GetClientRect")
        if bounds.right <= bounds.left or bounds.bottom <= bounds.top:
            return None
        point = w.POINT((bounds.left + bounds.right) // 2, (bounds.top + bounds.bottom) // 2)
        if not self.to_screen(host, ctypes.byref(point)):
            raise win_error("ClientToScreen")
        if self.child_at_screen_point(frame, point) != host:
            return None

        # Follow the point through the Astra-owned controller. The render HWND
        # can belong to the WebView2 browser process rather than the Astra PID.
        parent = host
        name = ctypes.create_unicode_buffer(256)
        while (child := self.child_at_screen_point(parent, point)) and child != parent:
            if browser.native.class_name(child, name, len(name)) and name.value == WEBVIEW_RENDER_CLASS:
                self.window_thread(browser, child)
                return child, point
            parent = child
        return None


def wait(browser, deadline, description, accept):
    while time.monotonic() < deadline:
        browser.ensure_running()
        if result := accept():
            return result
        time.sleep(0.05)
    raise SmokeFailure(f"Timed out waiting for {description}")


def read_samples(fixture):
    with fixture.lock:
        return dict(fixture.samples)


def verify_precision_wheel(browser, fixture, deadline, report, send):
    def measurements():
        samples = read_samples(fixture)
        if samples.get("wheel", 0) > 0 and samples.get("scroll", 0) > 0:
            return samples
        return None

    send(PRECISION_WHEEL_DELTA)
    samples = wait(browser, deadline, "a sub-detent wheel event and scroll offset", measurements)
    if "wheel-reference" in samples:
        raise SmokeFailure("The page recorded multiple wheel events before the reference input")
    send(FULL_WHEEL_DELTA)
    reference = wait(
        browser, deadline, "a full-detent reference wheel event",
        lambda: read_samples(fixture).get("wheel-reference"),
    )
    if samples["wheel"] >= reference:
        raise SmokeFailure("The sub-detent wheel event was as large as a full detent")
    report.update(
        wheel_delta_y=samples["wheel"],
        reference_wheel_delta_y=reference,
        scroll_y_css_pixels=samples["scroll"],
    )


def exercise_isolated(browser, fixture, deadline, report, wheel, frame, thread):
    edit = browser.address(frame)
    if not edit:
        raise SmokeFailure("Astra's address edit is missing")
    browser.key(frame, ord("L"), VK_CONTROL)
    wait(
        browser, deadline - 1, "keyboard focus on the isolated address edit",
        lambda: wheel.active_edit(thread, frame, edit),
    )
    target, point = wait(
        browser, deadline - 1, "an owned WebView2 render widget at the pane center",
        lambda: wheel.target(browser, frame),
    )
    if read_samples(fixture) != {"ready": 0}:
        raise SmokeFailure("The page received input or scrolled before the wheel was posted")
    if not all(-32768 <= value <= 32767 for value in (point.x, point.y)):
        raise SmokeFailure("The WebView2 test point exceeds WM_MOUSEWHEEL's signed coordinates")

    coordinates = ctypes.c_int32(((point.y & 0xFFFF) << 16) | (point.x & 0xFFFF)).value

    def send(delta):
        browser.require_owned(frame)
        wheel.window_thread(browser, target)
        if not wheel.active_edit(thread, frame, edit):
            raise SmokeFailure("The address focus changed before wheel input")
        packet = (delta & 0xFFFF) << 16
        if not browser.native.post_message(target, WM_MOUSEWHEEL, packet, coordinates):
            raise win_error("PostMessageW(WM_MOUSEWHEEL)")

    report.update(
        wheel_target_window_class=WEBVIEW_RENDER_CLASS,
        wheel_point_screen_px=[point.x, point.y],
    )
    verify_precision_wheel(browser, fixture, deadline, report, send)
    browser.require_owned(edit)
    if not wheel.active_edit(thread, frame, edit):
        raise SmokeFailure("WebView2 scrolling changed the isolated address focus")
    report["address_focus_preserved"] = True


def exercise(browser, fixture, deadline, report, isolated=None):
    frame = wait(
        browser, deadline - 3, "an owned Astra frame",
        lambda: next(iter(browser.frames()), None),
    )
    if isolated:
        thread = isolated.window_thread(browser, frame)
    browser.navigate(frame, fixture.url("one"))
    wait(
        browser, deadline - 2, "the loopback WebView2 page",
        lambda: "ready" in read_samples(fixture),
    )

    if isolated:
        exercise_isolated(browser, fixture, deadline, report, isolated, frame, thread)
        return

    wheel = WheelInput()
    report["windows_wheel_routing"] = wheel.mode()
    browser.require_owned(frame)
    if wheel.foreground() != frame:
        wheel.activate(frame)
    wait(
        browser, deadline - 1.5, "the disposable Astra window to be foreground",
        lambda: wheel.foreground() == frame,
    )
    edit = browser.address(frame)
    if not edit:
        raise SmokeFailure("Astra's address edit is missing")
    browser.key(frame, ord("L"), VK_CONTROL)
    wait(
        browser, deadline - 1, "keyboard focus on the address edit",
        lambda: wheel.active_edit(frame, edit),
    )

    rect = w.RECT()
    if not browser.native.window_rect(frame, ctypes.byref(rect)):
        raise win_error("GetWindowRect")
    hover = ((rect.left + rect.right) // 2, (rect.top + rect.bottom) // 2)
    previous = wheel.cursor()
    try:
        if not wheel.move(*hover):
            raise win_error("SetCursorPos")
        hit = wheel.hit(w.POINT(*hover))
        if not hit or hit in {frame, edit} or wheel.root(hit, GA_ROOT) != frame:
            raise SmokeFailure("The pointer did not land over the owned WebView2 pane")
        if read_samples(fixture) != {"ready": 0}:
            raise SmokeFailure("The page received input or scrolled before the wheel was sent")

        # A real Win32 input injection supplies signed wheel data to whichever
        # window Windows chooses. Posting WM_MOUSEWHEEL cannot exercise that path.
        def send(delta):
            browser.require_owned(frame)
            if wheel.cursor() != hover or not wheel.active_edit(frame, edit):
                raise SmokeFailure("The cursor or address focus changed before native input")
            packet = Input(
                mouse=MouseInput(
                    mouse_data=ctypes.c_uint32(delta).value,
                    flags=MOUSEEVENTF_WHEEL,
                )
            )
            if wheel.send(1, ctypes.byref(packet), ctypes.sizeof(packet)) != 1:
                raise win_error("SendInput wheel")

        verify_precision_wheel(browser, fixture, deadline, report, send)
        if not wheel.active_edit(frame, edit):
            raise SmokeFailure("WebView2 scrolling changed keyboard focus")
        report["address_focus_preserved"] = True
    finally:
        if wheel.cursor() == hover:
            wheel.move(*previous)


def close(browser):
    if browser.process.poll() is not None:
        return
    try:
        for frame in browser.frames():
            browser.post(frame, WM_CLOSE)
        browser.process.wait(timeout=0.8)
    except (OSError, SmokeFailure, subprocess.TimeoutExpired):
        browser.process.kill()
        browser.process.wait(timeout=0.8)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--out", type=Path, default=Path("out/wheel-live"))
    parser.add_argument(
        "--isolated-desktop", action="store_true",
        help="Verify Win32 message delivery to WebView2 on a private Astra test desktop",
    )
    args = parser.parse_args()
    args.exe = args.exe.resolve()
    if sys.platform != "win32" or not args.exe.is_file():
        parser.error("Provide an existing Windows Astra executable")
    args.out.mkdir(parents=True, exist_ok=True)
    with args.exe.open("rb") as executable:
        report = {
            "exe": str(args.exe),
            "sha256": hashlib.file_digest(executable, "sha256").hexdigest(),
            "requested_win32_wheel_delta": PRECISION_WHEEL_DELTA,
            "reference_win32_wheel_delta": FULL_WHEEL_DELTA,
        }
    try:
        isolated = None
        if args.isolated_desktop:
            report.update(desktop_mode="isolated", evidence_scope="webview2_message_delivery")
            isolated = IsolatedWheel()
        with (
            tempfile.TemporaryDirectory(prefix="astra-wheel-", ignore_cleanup_errors=True) as profile,
            loopback_fixture() as fixture,
        ):
            fixture.html = PAGE
            fixture.RequestHandlerClass = WheelFixture
            fixture.samples = {}
            deadline = time.monotonic() + 12
            native = isolated.native() if isolated else Native()
            browser = Browser(native, args.exe, Path(profile), args.out, restore=False)
            try:
                exercise(browser, fixture, deadline, report, isolated)
            finally:
                close(browser)
                report["beacons"] = read_samples(fixture)
        report["status"] = "passed"
        source = "Posted WM_MOUSEWHEEL" if isolated else "Native wheel"
        print(
            f"PASS  {source} ({PRECISION_WHEEL_DELTA}) scrolled WebView2 "
            f"by {report['scroll_y_css_pixels']} CSS pixels"
        )
    except (OSError, SmokeFailure, subprocess.SubprocessError) as error:
        report.update(status="failed", failure=str(error))
        print(f"FAIL  {error}", file=sys.stderr)
    (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
