"""Run Astra's Windows UI smoke test against loopback fixtures.

    python tests/smoke.py --exe target/release/astra.exe --out out/smoke

Only windows owned by the launched Astra process receive UI messages or are
captured. The test uses a disposable profile and makes no global input calls.
"""

import argparse
from collections import Counter
from contextlib import contextmanager
import ctypes
from ctypes import wintypes
from dataclasses import dataclass
import http.server
import json
from pathlib import Path
import queue
import struct
import subprocess
import sys
import tempfile
import threading
import time
from urllib.parse import urlsplit
import zlib


FRAME_CLASS = "AstraBrowserFrame"
PAGES = {
    "one": (12, 98, 85),
    "two": (104, 72, 152),
    "three": (33, 83, 140),
    "four": (153, 80, 52),
}

WM_CLOSE = 0x0010
WM_SETTEXT = 0x000C
WM_GETTEXT = 0x000D
WM_KEYDOWN = 0x0100
WM_KEYUP = 0x0101
VK_RETURN = 0x0D
VK_SHIFT = 0x10
VK_CONTROL = 0x11
VK_BROWSER_BACK = 0xA6
VK_BROWSER_FORWARD = 0xA7
SMTO_BLOCK = 0x0001
SMTO_ABORTIFHUNG = 0x0002
SMTO_ERRORONEXIT = 0x0020
PW_RENDERFULLCONTENT = 0x0002


class SmokeFailure(RuntimeError):
    pass


class FixtureServer(http.server.ThreadingHTTPServer):
    daemon_threads = True

    def __init__(self):
        self.html = (Path(__file__).parent / "fixtures" / "smoke.html").read_bytes()
        self.documents = Counter()
        self.ready = Counter()
        self.lock = threading.Lock()
        super().__init__(("127.0.0.1", 0), FixtureHandler)

    def url(self, page):
        return f"http://127.0.0.1:{self.server_port}/smoke/{page}"

    def beacons(self, page):
        with self.lock:
            return self.ready[page]


class FixtureHandler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        path = urlsplit(self.path).path
        page = path.removeprefix("/smoke/")
        if page in PAGES:
            html = self.server.html
            with self.server.lock:
                self.server.documents[page] += 1
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Length", str(len(html)))
            self.send_header("Cache-Control", "no-cache")
            self.end_headers()
            self.wfile.write(html)
            return

        page = path.removeprefix("/smoke/ready/")
        if path.startswith("/smoke/ready/") and page in PAGES:
            with self.server.lock:
                self.server.ready[page] += 1
            self.send_response(204)
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            return

        self.send_error(404)

    def log_message(self, format, *args):
        pass


@contextmanager
def loopback_fixture():
    with FixtureServer() as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield server
        finally:
            server.shutdown()
            thread.join()


class BitmapHeader(ctypes.Structure):
    _fields_ = [
        ("size", wintypes.DWORD),
        ("width", wintypes.LONG),
        ("height", wintypes.LONG),
        ("planes", wintypes.WORD),
        ("bit_count", wintypes.WORD),
        ("compression", wintypes.DWORD),
        ("image_size", wintypes.DWORD),
        ("x_pixels_per_meter", wintypes.LONG),
        ("y_pixels_per_meter", wintypes.LONG),
        ("colors_used", wintypes.DWORD),
        ("colors_important", wintypes.DWORD),
    ]


@dataclass(frozen=True)
class Capture:
    width: int
    height: int
    pixels: bytes

    def samples(self):
        for y in range(self.height // 4, self.height * 9 // 10, 13):
            for x in range(self.width // 10, self.width * 9 // 10, 13):
                offset = 4 * (y * self.width + x)
                blue, green, red, _ = self.pixels[offset : offset + 4]
                yield (red, green, blue)

    def contains(self, expected):
        samples = list(self.samples())
        matched = sum(
            all(abs(actual - wanted) <= 8 for actual, wanted in zip(sample, expected))
            for sample in samples
        )
        return matched >= max(1, len(samples) // 5)

    def save(self, destination):
        def chunk(tag, data):
            return (
                struct.pack(">I", len(data))
                + tag
                + data
                + struct.pack(">I", zlib.crc32(tag + data))
            )

        stride = self.width * 4
        scanlines = bytearray()
        row = bytearray(self.width * 3)
        for start in range(0, len(self.pixels), stride):
            end = start + stride
            row[0::3] = self.pixels[start + 2 : end : 4]
            row[1::3] = self.pixels[start + 1 : end : 4]
            row[2::3] = self.pixels[start:end:4]
            scanlines.append(0)
            scanlines.extend(row)

        header = struct.pack(">IIBBBBB", self.width, self.height, 8, 2, 0, 0, 0)
        destination.write_bytes(
            b"\x89PNG\r\n\x1a\n"
            + chunk(b"IHDR", header)
            + chunk(b"IDAT", zlib.compress(scanlines))
            + chunk(b"IEND", b"")
        )


def bind(dll, name, result, *arguments):
    function = getattr(dll, name)
    function.restype = result
    function.argtypes = arguments
    return function


def win_error(operation):
    code = ctypes.get_last_error()
    message = (
        ctypes.FormatError(code).strip() if code else "Windows reported no error code"
    )
    return OSError(f"{operation} failed ({code}): {message}")


class Native:
    def __init__(self):
        user32 = ctypes.WinDLL("user32.dll", use_last_error=True)
        gdi32 = ctypes.WinDLL("gdi32.dll", use_last_error=True)
        hwnd, boolean = wintypes.HWND, wintypes.BOOL
        handle, dc = wintypes.HANDLE, wintypes.HDC
        lparam, wparam = wintypes.LPARAM, wintypes.WPARAM
        uint, uint_ptr = wintypes.UINT, ctypes.c_size_t
        self.enumerator = ctypes.WINFUNCTYPE(boolean, hwnd, lparam)
        self.enum_windows = bind(
            user32, "EnumWindows", boolean, self.enumerator, lparam
        )
        self.window_pid = bind(
            user32,
            "GetWindowThreadProcessId",
            wintypes.DWORD,
            hwnd,
            ctypes.POINTER(wintypes.DWORD),
        )
        self.visible = bind(user32, "IsWindowVisible", boolean, hwnd)
        self.class_name = bind(
            user32, "GetClassNameW", ctypes.c_int, hwnd, wintypes.LPWSTR, ctypes.c_int
        )
        self.find_child = bind(
            user32,
            "FindWindowExW",
            hwnd,
            hwnd,
            hwnd,
            wintypes.LPCWSTR,
            wintypes.LPCWSTR,
        )
        self.window_title = bind(
            user32, "GetWindowTextW", ctypes.c_int, hwnd, wintypes.LPWSTR, ctypes.c_int
        )
        self.window_rect = bind(
            user32, "GetWindowRect", boolean, hwnd, ctypes.POINTER(wintypes.RECT)
        )
        self.send_timeout = bind(
            user32,
            "SendMessageTimeoutW",
            ctypes.c_ssize_t,
            hwnd,
            uint,
            wparam,
            lparam,
            uint,
            uint,
            ctypes.POINTER(uint_ptr),
        )
        self.post_message = bind(
            user32, "PostMessageW", boolean, hwnd, uint, wparam, lparam
        )
        self.map_key = bind(user32, "MapVirtualKeyW", uint, uint, uint)
        self.print_window = bind(user32, "PrintWindow", boolean, hwnd, dc, uint)
        self.create_dc = bind(gdi32, "CreateCompatibleDC", dc, dc)
        self.delete_dc = bind(gdi32, "DeleteDC", boolean, dc)
        self.create_dib = bind(
            gdi32,
            "CreateDIBSection",
            wintypes.HBITMAP,
            dc,
            ctypes.POINTER(BitmapHeader),
            uint,
            ctypes.POINTER(ctypes.c_void_p),
            handle,
            wintypes.DWORD,
        )
        self.select_object = bind(gdi32, "SelectObject", handle, dc, handle)
        self.delete_object = bind(gdi32, "DeleteObject", boolean, handle)
        self.flush = bind(gdi32, "GdiFlush", boolean)
        set_dpi = bind(user32, "SetProcessDpiAwarenessContext", boolean, handle)
        set_dpi(
            ctypes.c_void_p(-4)
        )  # Physical pixel bounds on a per-monitor DPI desktop.

    def pid(self, hwnd):
        pid = wintypes.DWORD()
        return pid.value if self.window_pid(hwnd, ctypes.byref(pid)) else None


class Browser:
    def __init__(self, native, exe, profile, output, restore, *, launch_args=()):
        self.native = native
        args = [
            str(exe),
            "--data-dir",
            str(profile),
            "--no-first-run",
            "--size",
            "1280x800",
        ]
        if not restore:
            args.append("--no-restore")
        args.extend(launch_args)
        log = output / ("restarted-process.log" if restore else "first-process.log")
        with log.open("wb") as stream:
            self.process = subprocess.Popen(
                args,
                cwd=exe.parent,
                stdin=subprocess.DEVNULL,
                stdout=stream,
                stderr=subprocess.STDOUT,
            )

    def ensure_running(self):
        code = self.process.poll()
        if code is not None:
            raise SmokeFailure(f"Astra exited during the test with code {code}")

    def owns(self, hwnd):
        return self.process.poll() is None and self.native.pid(hwnd) == self.process.pid

    def require_owned(self, hwnd):
        if not self.owns(hwnd):
            raise SmokeFailure("Astra's owned window disappeared")

    def frames(self, *, extra_classes=()):
        handles = []

        @self.native.enumerator
        def visit(hwnd, unused):
            if self.owns(hwnd) and self.native.visible(hwnd):
                name = ctypes.create_unicode_buffer(256)
                self.native.class_name(hwnd, name, len(name))
                if name.value == FRAME_CLASS or name.value in extra_classes:
                    handles.append(hwnd)
            return True

        if not self.native.enum_windows(visit, 0):
            raise win_error("EnumWindows")
        return handles

    def address(self, frame):
        self.require_owned(frame)
        edit = self.native.find_child(frame, None, "Edit", None)
        if edit:
            self.require_owned(edit)
        return edit

    def send(self, hwnd, message, value, buffer):
        self.require_owned(hwnd)
        result = ctypes.c_size_t()
        flags = SMTO_BLOCK | SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT
        ctypes.set_last_error(0)
        if not self.native.send_timeout(
            hwnd,
            message,
            value,
            ctypes.addressof(buffer),
            flags,
            750,
            ctypes.byref(result),
        ):
            raise win_error("SendMessageTimeoutW")
        return result.value

    def post(self, hwnd, message, value=0, extra=0):
        self.require_owned(hwnd)
        if not self.native.post_message(hwnd, message, value, extra):
            raise win_error("PostMessageW")

    def stroke(self, hwnd, key, pressed):
        scan = self.native.map_key(key, 4)  # MAPVK_VK_TO_VSC_EX
        extra = 1 | ((scan & 0xFF) << 16)
        if scan >> 8:
            extra |= 1 << 24
        if not pressed:
            extra |= 3 << 30
        self.post(
            hwnd, WM_KEYDOWN if pressed else WM_KEYUP, key, ctypes.c_int32(extra).value
        )

    def key(self, hwnd, key, *modifiers):
        for modifier in modifiers:
            self.stroke(hwnd, modifier, True)
        self.stroke(hwnd, key, True)
        self.stroke(hwnd, key, False)
        for modifier in reversed(modifiers):
            self.stroke(hwnd, modifier, False)

    def navigate(self, frame, url):
        edit = self.address(frame)
        if not edit:
            raise SmokeFailure("Astra's address edit is missing")
        buffer = ctypes.create_unicode_buffer(url)
        if not self.send(edit, WM_SETTEXT, 0, buffer):
            raise SmokeFailure("Astra's address edit rejected the fixture URL")
        self.key(edit, VK_RETURN)

    def state(self, frame):
        edit = self.address(frame)
        if not edit:
            return None
        address = ctypes.create_unicode_buffer(4096)
        self.send(edit, WM_GETTEXT, len(address), address)
        self.require_owned(frame)
        title = ctypes.create_unicode_buffer(1024)
        self.native.window_title(frame, title, len(title))
        return title.value, address.value

    def capture(self, frame, flags, *, top_height=None):
        # PrintWindow calls into the application's UI thread. Bound the wait
        # independently so a hung frame can still be terminated by cleanup.
        completed = queue.Queue(maxsize=1)

        def capture_owned():
            try:
                completed.put(self.capture_owned(frame, flags, top_height))
            except (OSError, SmokeFailure) as error:
                completed.put(error)

        threading.Thread(target=capture_owned, daemon=True).start()
        try:
            result = completed.get(timeout=8)
        except queue.Empty:
            raise SmokeFailure("PrintWindow timed out on Astra's frame") from None
        if isinstance(result, Exception):
            raise result
        return result

    def capture_owned(self, frame, flags, top_height=None):
        self.require_owned(frame)
        rect = wintypes.RECT()
        if not self.native.window_rect(frame, ctypes.byref(rect)):
            raise win_error("GetWindowRect")
        width, height = rect.right - rect.left, rect.bottom - rect.top
        if top_height is not None:
            height = min(height, top_height)
        if not 0 < width * height <= 50_000_000 or width <= 0 or height <= 0:
            raise SmokeFailure(f"Astra has invalid capture dimensions {width}×{height}")

        dc = self.native.create_dc(None)
        if not dc:
            raise win_error("CreateCompatibleDC")
        bitmap = previous = None
        try:
            pixels = ctypes.c_void_p()
            header = BitmapHeader(ctypes.sizeof(BitmapHeader), width, -height, 1, 32)
            bitmap = self.native.create_dib(
                dc, ctypes.byref(header), 0, ctypes.byref(pixels), None, 0
            )
            if not bitmap or not pixels:
                raise win_error("CreateDIBSection")
            previous = self.native.select_object(dc, bitmap)
            if not previous or previous == ctypes.c_void_p(-1).value:
                previous = None
                raise win_error("SelectObject")
            self.require_owned(frame)
            if not self.native.print_window(frame, dc, flags):
                raise win_error("PrintWindow")
            self.native.flush()
            return Capture(width, height, ctypes.string_at(pixels, width * height * 4))
        finally:
            if previous:
                self.native.select_object(dc, previous)
            if bitmap:
                self.native.delete_object(bitmap)
            self.native.delete_dc(dc)

    def kill(self):
        if self.process.poll() is None:
            self.process.kill()
        return self.process.wait(timeout=10)

    def cleanup(self):
        if self.process.poll() is not None:
            return
        try:
            for hwnd in self.frames():
                if self.owns(hwnd):
                    self.post(hwnd, WM_CLOSE)
            self.process.wait(timeout=5)
        except (OSError, SmokeFailure, subprocess.TimeoutExpired):
            self.kill()


class Smoke:
    def __init__(self, args, profile, server):
        self.args = args
        self.profile = profile
        self.server = server
        self.native = Native()
        self.browser = None
        self.checks = []
        self.captures = {}
        self.screenshot_failures = []

    def passed(self, description):
        self.checks.append(description)
        print(f"PASS  {description}", flush=True)

    def start(self, restore):
        self.browser = Browser(
            self.native, self.args.exe, self.profile, self.args.out, restore
        )

    def wait(self, description, accept):
        deadline = time.monotonic() + self.args.timeout
        last_error = None
        while time.monotonic() < deadline:
            self.browser.ensure_running()
            try:
                if result := accept():
                    return result
            except OSError as error:
                last_error = error
            time.sleep(0.1)

        states = {}
        for frame in self.browser.frames():
            try:
                states[f"0x{frame:x}"] = self.browser.state(frame)
            except (OSError, SmokeFailure) as error:
                states[f"0x{frame:x}"] = str(error)
        with self.server.lock:
            beacons = dict(self.server.ready)
        raise SmokeFailure(
            f"Timed out waiting for {description}. Windows (title, address): {states!r}. "
            f"Fixture callbacks: {beacons!r}. Last Win32 error: {last_error}."
        )

    def window_count(self, count):
        frames = self.browser.frames()
        if len(frames) == count and all(
            self.browser.address(frame) for frame in frames
        ):
            return frames
        return None

    def has_page(self, frame, page):
        title = f"Astra Fixture {page.title()} \u2014 Astra"
        return self.browser.state(frame) == (title, self.server.url(page))

    def page(self, frame, page, previous_beacons=None):
        self.wait(
            f"fixture {page} to render",
            lambda: self.has_page(frame, page)
            and (
                previous_beacons is None or self.server.beacons(page) > previous_beacons
            ),
        )

    def navigate(self, frame, page):
        before = self.server.beacons(page)
        self.browser.navigate(frame, self.server.url(page))
        self.page(frame, page, before)

    def blank_tab(self, frame):
        self.wait(
            "a new tab with an empty native address edit",
            lambda: self.browser.state(frame) == ("New tab \u2014 Astra", ""),
        )

    def verify_screenshot(self, frame, filename, description, page=None):
        try:
            self.screenshot(frame, filename, page)
            self.passed(description)
        except SmokeFailure as error:
            self.screenshot_failures.append(str(error))
            print(f"FAIL  {error}", file=sys.stderr, flush=True)

    def screenshot(self, frame, filename, page=None):
        expected = PAGES[page] if page else None
        attempted_capture = None
        errors = set()
        deadline = time.monotonic() + min(self.args.timeout, 5)
        while time.monotonic() < deadline:
            for flags in (PW_RENDERFULLCONTENT, 0):
                try:
                    capture = self.browser.capture(frame, flags)
                except OSError as error:
                    errors.add(str(error))
                    continue
                matched = (
                    capture.contains(expected)
                    if expected
                    else len(set(capture.samples())) >= 4
                )
                if matched:
                    capture.save(self.args.out / filename)
                    self.captures[filename] = {
                        "width": capture.width,
                        "height": capture.height,
                    }
                    return
                if flags == PW_RENDERFULLCONTENT or attempted_capture is None:
                    attempted_capture = capture
            time.sleep(0.2)
        if attempted_capture:
            attempted = self.args.out / f"attempted-{filename}"
            attempted_capture.save(attempted)
            criteria = (
                f"fixture {page}'s background" if page else "a non-uniform surface"
            )
            raise SmokeFailure(
                f"PrintWindow capture did not show {criteria}. Saved {attempted}."
            )
        raise SmokeFailure(
            f"PrintWindow could not capture Astra. {'; '.join(sorted(errors))}"
        )

    def run(self):
        self.start(restore=False)
        (main,) = self.wait(
            "one Astra frame with a native edit", lambda: self.window_count(1)
        )
        self.blank_tab(main)
        self.passed("Native shell and new tab")
        self.verify_screenshot(
            main, "new-tab.png", "New-tab screenshot captures native content"
        )

        self.navigate(main, "one")
        self.navigate(main, "two")
        before = self.server.beacons("one")
        self.browser.key(main, VK_BROWSER_BACK)
        self.page(main, "one", before)
        before = self.server.beacons("two")
        self.browser.key(main, VK_BROWSER_FORWARD)
        self.page(main, "two", before)
        self.passed("Native address entry, WebView2 rendering, Back, and Forward")
        self.verify_screenshot(
            main,
            "local-web-page.png",
            "Local page screenshot contains rendered fixture pixels",
            "two",
        )

        self.browser.key(main, ord("T"), VK_CONTROL)
        self.blank_tab(main)
        self.navigate(main, "three")
        self.browser.key(main, ord("W"), VK_CONTROL)
        self.page(main, "two")
        before = self.server.beacons("three")
        self.browser.key(main, ord("T"), VK_CONTROL, VK_SHIFT)
        self.page(main, "three", before)
        self.passed("Ctrl+T, Ctrl+W, and Ctrl+Shift+T")

        self.browser.key(main, ord("N"), VK_CONTROL)
        frames = self.wait("two native Astra frames", lambda: self.window_count(2))
        (second,) = (frame for frame in frames if frame != main)
        self.blank_tab(second)
        self.navigate(second, "four")
        self.page(main, "three")
        self.passed("Ctrl+N and independent navigation in the second window")

        # The app batches saves on a 750 ms timer, then commits on its writer.
        time.sleep(2)
        before = {page: self.server.beacons(page) for page in ("three", "four")}
        with self.server.lock:
            documents = self.server.documents.copy()

        def paused_frames():
            frames = self.window_count(2)
            if frames and all(
                self.browser.state(frame) == ("New tab \u2014 Astra", "") for frame in frames
            ):
                return frames
            return None

        for attempt in range(1, 3):
            self.browser.ensure_running()
            if self.browser.kill() == 0:
                raise SmokeFailure("Forced termination returned a clean exit status")
            self.start(restore=True)
            frames = self.wait(f"both windows to open paused on restart {attempt}", paused_frames)
            with self.server.lock:
                if self.server.documents != documents:
                    raise SmokeFailure("A saved page requested its URL before selection")
        self.passed("Recovered both windows paused after two forced exits")

        # The first window's second tab is the recovered page. The second
        # window's second tab is its start page, leaving its only URL paused.
        for frame in frames:
            self.browser.key(frame, ord("2"), VK_CONTROL)
        restored_first = self.wait(
            "the original second tab to restore after selection",
            lambda: next((frame for frame in frames if self.has_page(frame, "three")), None),
        )
        (restored_second,) = (frame for frame in frames if frame != restored_first)
        self.page(restored_first, "three", before["three"])
        with self.server.lock:
            if self.server.documents["four"] != documents["four"]:
                raise SmokeFailure("Selecting a tab caused the other window to load")
        self.browser.key(restored_second, ord("1"), VK_CONTROL)
        self.page(restored_second, "four", before["four"])
        self.passed("Restored both saved pages when their tabs were selected")
        self.verify_screenshot(
            restored_second,
            "restored-session.png",
            "Recovered window screenshot contains rendered fixture pixels",
            "four",
        )
        if self.screenshot_failures:
            raise SmokeFailure("One or more screenshot checks failed")


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "--exe", required=True, type=Path, help="Astra executable to test"
    )
    parser.add_argument(
        "--out",
        type=Path,
        default=Path("out/smoke"),
        help="directory for screenshots, process logs, and results",
    )
    parser.add_argument(
        "--timeout", type=float, default=30, help="seconds per state transition"
    )
    args = parser.parse_args()
    if sys.platform != "win32":
        parser.error("the Astra Win32 UI smoke test requires Windows")
    if not 0 < args.timeout < float("inf"):
        parser.error("--timeout must be a finite positive number")
    args.exe = args.exe.resolve()
    args.out = args.out.resolve()
    if not args.exe.is_file():
        parser.error(f"Astra executable does not exist at {args.exe}")
    args.out.mkdir(parents=True, exist_ok=True)

    started = time.monotonic()
    checks, captures, screenshot_failures, failure = [], {}, [], None
    temp = tempfile.TemporaryDirectory(
        prefix="astra-ui-smoke-", ignore_cleanup_errors=True
    )
    profile = Path(temp.name).resolve()
    try:
        with loopback_fixture() as server:
            smoke = Smoke(args, profile, server)
            checks, captures = smoke.checks, smoke.captures
            screenshot_failures = smoke.screenshot_failures
            try:
                smoke.run()
            finally:
                if smoke.browser:
                    smoke.browser.cleanup()
    except (OSError, SmokeFailure, subprocess.SubprocessError) as error:
        failure = str(error)
        print(f"FAIL  {failure}", file=sys.stderr)
    finally:
        temp.cleanup()

    if profile.exists():
        print(
            f"Windows left files open in the disposable profile at {profile}",
            file=sys.stderr,
        )
    report = {
        "status": "failed" if failure else "passed",
        "executable": str(args.exe),
        "checks": checks,
        "screenshots": captures,
        "screenshot_failures": screenshot_failures,
        "failure": failure,
        "elapsed_seconds": round(time.monotonic() - started, 2),
    }
    report_path = args.out / "results.json"
    report_path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(f"Results written to {report_path}")
    return int(failure is not None)


if __name__ == "__main__":
    sys.exit(main())
