"""Exercise Astra tab shortcuts, mouse controls, and reloads on loopback pages."""

import argparse
from collections import Counter
from contextlib import closing, contextmanager
import ctypes
from ctypes import wintypes
from dataclasses import asdict, dataclass
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import re
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
from urllib.parse import parse_qs, urlsplit

from smoke import Browser, Native, SmokeFailure, VK_CONTROL, VK_SHIFT, bind, win_error


VK_TAB = 0x09
VK_ESCAPE = 0x1B
VK_PAGE_UP = 0x21
VK_PAGE_DOWN = 0x22
VK_F5 = 0x74
WM_CANCELMODE = 0x001F
WM_CONTEXTMENU = 0x007B
WM_CHAR = 0x0102
WM_MOUSEMOVE = 0x0200
WM_LBUTTONDOWN = 0x0201
WM_LBUTTONUP = 0x0202
WM_MBUTTONDOWN = 0x0207
WM_MBUTTONUP = 0x0208
MK_LBUTTON = 0x0001
MK_MBUTTON = 0x0010
GA_ROOT = 2

ROUTE = re.compile(r"/tabflows/(page|asset|ready)/(0[1-9]|1[0-3])")


def fixture_title(page, revision):
    return f"Astra Tab Flow {page:02d} r{revision}"


@dataclass(frozen=True)
class Ready:
    document: int
    asset: int
    navigation: str


class FixtureServer(ThreadingHTTPServer):
    daemon_threads = True

    def __init__(self):
        self.documents = Counter()
        self.assets = Counter()
        self.ready = {}
        self.lock = threading.Lock()
        super().__init__(("127.0.0.1", 0), FixtureHandler)

    def url(self, page):
        return f"http://127.0.0.1:{self.server_port}/tabflows/page/{page:02d}"

    def observed(self, page):
        with self.lock:
            return self.ready.get(page)


class FixtureHandler(BaseHTTPRequestHandler):
    def do_GET(self):
        url = urlsplit(self.path)
        match = ROUTE.fullmatch(url.path)
        if match is None:
            self.send_error(404)
            return
        route, number = match.groups()
        page = int(number)

        if route == "page":
            with self.server.lock:
                self.server.documents[page] += 1
                revision = self.server.documents[page]
            self.respond(
                "text/html; charset=utf-8", fixture_html(page, revision), "no-store"
            )
        elif route == "asset":
            with self.server.lock:
                self.server.assets[page] += 1
                revision = self.server.assets[page]
            self.respond(
                "text/javascript",
                f"window.assetRevision = {revision};",
                "max-age=3600, immutable",
            )
        else:
            self.accept_ready(page, url.query)

    def respond(self, media_type, content, cache_policy):
        data = content.encode("utf-8")
        self.send_response(200)
        self.send_header("Content-Type", media_type)
        self.send_header("Content-Length", str(len(data)))
        self.send_header("Cache-Control", cache_policy)
        self.end_headers()
        self.wfile.write(data)

    def accept_ready(self, page, query):
        values = parse_qs(query)
        try:
            observed = Ready(
                int(values["document"][0]), int(values["asset"][0]), values["type"][0]
            )
        except (KeyError, ValueError):
            self.send_error(400)
            return

        with self.server.lock:
            prior = self.server.ready.get(page)
            if prior is None or observed.document >= prior.document:
                self.server.ready[page] = observed
        self.send_response(204)
        self.send_header("Cache-Control", "no-store")
        self.end_headers()

    def log_message(self, _format, *args):
        pass


def fixture_html(page, revision):
    title = fixture_title(page, revision)
    return f"""<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <link rel="icon" href="data:,">
  <title>{title}</title>
  <script src="/tabflows/asset/{page:02d}"></script>
</head>
<body>
  <h1>{title}</h1>
  <p>Local tab and reload integration fixture.</p>
  <script>
    addEventListener("pageshow", () => {{
      const navigation = performance.getEntriesByType("navigation")[0];
      const details = new URLSearchParams({{
        document: {revision}, asset: window.assetRevision, type: navigation.type,
      }});
      fetch(`/tabflows/ready/{page:02d}?${{details}}`, {{ cache: "no-store", keepalive: true }});
    }});
  </script>
</body>
</html>"""


@contextmanager
def loopback_tabs():
    with FixtureServer() as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield server
        finally:
            server.shutdown()
            thread.join()


def mouse_coordinates(point):
    x, y = point
    if not all(-32768 <= coordinate <= 32767 for coordinate in point):
        raise SmokeFailure(
            f"Mouse coordinates are outside the Win32 message range: {(x, y)}"
        )
    return ctypes.c_int32((x & 0xFFFF) | ((y & 0xFFFF) << 16)).value


def tab_slots(client_width, dpi, tab_count):
    """Horizontal layout for the fresh profile's ungrouped, unpinned tabs."""

    def pixels(dip):
        return (dip * dpi + 48) // 96

    unit = pixels(36 if client_width < pixels(425) else 40 if client_width < pixels(600) else 46)
    strip = client_width - 3 * min(unit, client_width // 3) - pixels(4)
    top = pixels(6)
    bottom = pixels(40) - pixels(2)
    button = bottom - top
    gap = pixels(3)
    slot = button + gap
    left = pixels(6) + slot
    if strip >= pixels(500):
        left += button + pixels(8)
    grip = pixels(58 if strip >= pixels(460) else 32)
    available = strip - pixels(6) - button - left - slot - grip
    minimum = pixels(120)
    if available < minimum * tab_count:
        raise SmokeFailure(
            f"Only {available} px available for {tab_count} default horizontal tab slots at {dpi} DPI"
        )
    width = min(available // tab_count, pixels(236))
    middle_y = (top + bottom) // 2
    return [(left + index * width, width - gap, middle_y) for index in range(tab_count)]


class TabFlows:
    def __init__(self, args, profiles, server):
        self.args = args
        self.profiles = profiles
        self.server = server
        self.native = Native()
        self.checks = {}
        self.browser = None
        self.frame = None
        self.profile = None
        user32 = ctypes.WinDLL("user32", use_last_error=True)
        hwnd, point = wintypes.HWND, wintypes.POINT
        self.get_client_rect = bind(
            user32, "GetClientRect", wintypes.BOOL, hwnd, ctypes.POINTER(wintypes.RECT)
        )
        self.get_dpi = bind(user32, "GetDpiForWindow", wintypes.UINT, hwnd)
        self.client_to_screen = bind(
            user32, "ClientToScreen", wintypes.BOOL, hwnd, ctypes.POINTER(point)
        )
        self.window_from_point = bind(user32, "WindowFromPoint", hwnd, point)
        self.root_window = bind(user32, "GetAncestor", hwnd, hwnd, wintypes.UINT)

    @contextmanager
    def session(self, name, pages):
        self.profile = self.profiles / name
        self.profile.mkdir()
        output = self.args.out / name
        output.mkdir(exist_ok=True)
        self.browser = Browser(
            self.native, self.args.exe, self.profile, output, restore=False
        )
        self.frame = None
        try:
            self.frame = self.wait(
                "one Astra frame with a native address edit", self.first_frame
            )
            for index, page in enumerate(pages):
                if index:
                    self.browser.key(self.frame, ord("T"), VK_CONTROL)
                self.wait(
                    "empty new tab before address entry",
                    lambda: self.browser.state(self.frame)
                    == ("New tab \u2014 Astra", ""),
                )
                self.browser.navigate(self.frame, self.server.url(page))
                self.active(page)
            self.wait_order(pages)
            yield
        finally:
            try:
                if self.frame and self.browser.owns(self.frame):
                    self.browser.post(self.frame, WM_CANCELMODE)
            finally:
                self.browser.cleanup()

    def first_frame(self):
        frames = self.browser.frames()
        if len(frames) == 1 and self.browser.address(frames[0]):
            return frames[0]
        return None

    def wait(self, description, condition, *, diagnostic=None):
        deadline = time.monotonic() + self.args.timeout
        last_error = None
        while time.monotonic() < deadline:
            self.browser.ensure_running()
            try:
                if result := condition():
                    return result
            except (OSError, sqlite3.OperationalError) as error:
                last_error = error
            time.sleep(0.10)
        detail = ""
        if diagnostic:
            try:
                detail = f" Observed {diagnostic()!r}."
            except (OSError, SmokeFailure, sqlite3.Error) as error:
                detail = f" State could not be read: {error}."
        win32 = f" Last system error: {last_error}." if last_error else ""
        raise SmokeFailure(f"Timed out waiting for {description}.{detail}{win32}")

    def active(self, page, *, after=None, require_reload=False, fresh_asset=False):
        def condition():
            ready = self.server.observed(page)
            if ready is None or (after and ready.document <= after.document):
                return None
            state = self.browser.state(self.frame)
            expected = (
                f"{fixture_title(page, ready.document)} \u2014 Astra",
                self.server.url(page),
            )
            if state != expected:
                return None
            if require_reload and ready.navigation != "reload":
                raise SmokeFailure(
                    f"Fixture {page:02d} reported {ready.navigation!r} after a reload shortcut"
                )
            if fresh_asset and ready.asset <= after.asset:
                raise SmokeFailure(
                    f"Ctrl+F5 reused cached fixture asset r{ready.asset} after r{after.asset}"
                )
            return ready

        return self.wait(
            f"fixture tab {page:02d} in the native title and address edit",
            condition,
            diagnostic=lambda: (
                self.browser.state(self.frame),
                self.server.observed(page),
            ),
        )

    def committed_tabs(self):
        db = self.profile / "profiles" / "Default" / "session.sqlite3"
        if not db.is_file():
            return []
        with closing(
            sqlite3.connect(db.as_uri() + "?mode=ro", uri=True, timeout=0.25)
        ) as conn:
            rows = conn.execute(
                "SELECT payload FROM session_rows WHERE kind = 4 AND owner = 0 ORDER BY position"
            )
            return [json.loads(payload) for (payload,) in rows]

    def wait_order(self, pages, pinned=None):
        expected = [self.server.url(page) for page in pages]

        def committed():
            tabs = self.committed_tabs()
            if [tab["url"] for tab in tabs] != expected:
                return None
            if pinned is not None and {tab["url"] for tab in tabs if tab["pinned"]} != {
                self.server.url(pinned)
            }:
                return None
            return tabs

        def describe():
            return [(tab["url"], tab["pinned"]) for tab in self.committed_tabs()]

        pin = f" and pinned tab {pinned}" if pinned is not None else ""
        self.wait(
            f"committed tab order {list(pages)}{pin}", committed, diagnostic=describe
        )

    def selected_by(self, key, page, *modifiers):
        self.browser.key(self.frame, key, *modifiers)
        return self.active(page)

    def number_keys(self):
        for page in range(1, 9):
            self.selected_by(ord(str(page)), page, VK_CONTROL)
        self.selected_by(ord("9"), 10, VK_CONTROL)
        return (
            "Ctrl+1 through Ctrl+8 select positions 1 through 8. Ctrl+9 selects tab 10."
        )

    def cycle_keys(self):
        self.selected_by(ord("1"), 1, VK_CONTROL)
        self.selected_by(VK_TAB, 10, VK_CONTROL, VK_SHIFT)
        self.selected_by(VK_TAB, 1, VK_CONTROL)
        self.selected_by(VK_TAB, 2, VK_CONTROL)
        self.selected_by(VK_TAB, 1, VK_CONTROL, VK_SHIFT)
        self.selected_by(VK_PAGE_UP, 10, VK_CONTROL)
        self.selected_by(VK_PAGE_DOWN, 1, VK_CONTROL)
        return "Forward and reverse tab cycling wrap across both ends. Page Up and Page Down also wrap."

    def reload(self, hard):
        page = 5
        before = self.selected_by(ord(str(page)), page, VK_CONTROL)
        self.browser.key(self.frame, VK_F5, *((VK_CONTROL,) if hard else ()))
        after = self.active(page, after=before, require_reload=True, fresh_asset=hard)
        return {"before": asdict(before), "after": asdict(after)}

    def slot(self, index, count, *, front=False):
        self.browser.require_owned(self.frame)
        rect = wintypes.RECT()
        if not self.get_client_rect(self.frame, ctypes.byref(rect)):
            raise win_error("GetClientRect")
        dpi = self.get_dpi(self.frame)
        if not dpi:
            raise win_error("GetDpiForWindow")
        left, width, y = tab_slots(rect.right - rect.left, dpi, count)[index]
        return left + (width // 6 if front else width // 2), y

    def mouse(self, message, point, flags=0):
        self.browser.post(self.frame, message, flags, mouse_coordinates(point))

    def to_screen(self, point):
        self.browser.require_owned(self.frame)
        screen = wintypes.POINT(*point)
        if not self.client_to_screen(self.frame, ctypes.byref(screen)):
            raise win_error("ClientToScreen")
        return screen

    def middle_close(self):
        self.active(13)
        point = self.slot(0, 3)
        self.mouse(WM_MBUTTONDOWN, point, MK_MBUTTON)
        self.mouse(WM_MBUTTONUP, point)
        self.wait_order((12, 13))
        self.active(13)
        return "Middle-click closed background tab 11 and preserved active tab 13."

    def drag_reorder(self):
        self.wait_order((12, 13))
        start = self.slot(1, 2)
        finish = self.slot(0, 2, front=True)
        for point in (start, finish):
            surface = self.window_from_point(self.to_screen(point))
            if not surface or self.root_window(surface, GA_ROOT) != self.frame:
                raise SmokeFailure(
                    "The owned Astra tab strip is covered at the drag location"
                )
        self.mouse(WM_LBUTTONDOWN, start, MK_LBUTTON)
        self.mouse(WM_MOUSEMOVE, finish, MK_LBUTTON)
        self.mouse(WM_LBUTTONUP, finish)
        self.wait_order((13, 12))
        self.selected_by(ord("2"), 12, VK_CONTROL)
        self.selected_by(ord("1"), 13, VK_CONTROL)
        return "Dragging tab 13 ahead of tab 12 changed their persisted order and numeric selection."

    def popup(self):
        handles = []

        @self.native.enumerator
        def visit(hwnd, unused):
            if self.browser.owns(hwnd) and self.native.visible(hwnd):
                name = ctypes.create_unicode_buffer(32)
                self.native.class_name(hwnd, name, len(name))
                if name.value == "#32768":
                    handles.append(hwnd)
            return True

        if not self.native.enum_windows(visit, 0):
            raise win_error("EnumWindows")
        return handles[0] if len(handles) == 1 else None

    def pin(self):
        tabs = self.committed_tabs()
        index = next(
            (
                index
                for index, tab in enumerate(tabs)
                if tab["url"] == self.server.url(12)
            ),
            None,
        )
        if index is None or len(tabs) != 2:
            raise SmokeFailure(
                "Pinning requires the two remaining unpinned fixture tabs"
            )
        point = self.slot(index, len(tabs))
        screen = self.to_screen(point)
        self.browser.post(
            self.frame,
            WM_CONTEXTMENU,
            self.frame,
            mouse_coordinates((screen.x, screen.y)),
        )
        menu = self.wait("Astra's owned native tab context menu", self.popup)
        try:
            self.browser.post(menu, WM_CHAR, ord("p"), 1)
            self.wait_order((12, 13), pinned=12)
        finally:
            if self.browser.owns(menu):
                self.browser.key(menu, VK_ESCAPE)
        self.selected_by(ord("1"), 12, VK_CONTROL)
        return "The native Pin tab command pinned tab 12 and placed it first."

    def record(self, name, action):
        try:
            detail = action()
        except (
            OSError,
            SmokeFailure,
            sqlite3.Error,
            subprocess.SubprocessError,
        ) as error:
            self.checks[name] = {"status": "failed", "detail": str(error)}
            print(f"FAIL  {name} - {error}", flush=True)
        else:
            self.checks[name] = {"status": "passed", "detail": detail}
            print(f"PASS  {name}", flush=True)

    def keyboard_flow(self):
        with self.session("keyboard", range(1, 11)):
            self.record("numeric tab shortcuts", self.number_keys)
            self.record("forward and reverse tab cycling", self.cycle_keys)
            self.record("F5 reload", lambda: self.reload(hard=False))
            self.record("Ctrl+F5 hard reload", lambda: self.reload(hard=True))
        return "Ten isolated tabs rendered their loopback fixture pages."

    def mouse_flow(self):
        with self.session("mouse", (11, 12, 13)):
            self.record("middle-click to close a background tab", self.middle_close)
            self.record("native tab drag reorder", self.drag_reorder)
            self.record("native tab context-menu pin", self.pin)
        return "Three isolated tabs rendered their loopback fixture pages."


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=Path("out/tabflows"))
    parser.add_argument("--timeout", type=float, default=15)
    args = parser.parse_args()
    if sys.platform != "win32":
        parser.error("the Astra tab-flow suite requires Windows")
    if not 0 < args.timeout < float("inf"):
        parser.error("--timeout must be a finite positive number")
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    if not args.exe.is_file():
        parser.error(f"Astra executable does not exist at {args.exe}")
    args.out.mkdir(parents=True, exist_ok=True)

    with tempfile.TemporaryDirectory(
        prefix="astra-tabflows-", ignore_cleanup_errors=True
    ) as root:
        with loopback_tabs() as server:
            suite = TabFlows(args, Path(root).resolve(), server)
            suite.record("keyboard tab setup and cleanup", suite.keyboard_flow)
            suite.record("mouse tab setup and cleanup", suite.mouse_flow)

    results = {
        "executable": str(args.exe),
        "sha256": hashlib.sha256(args.exe.read_bytes()).hexdigest(),
        "checks": suite.checks,
    }
    destination = args.out / "results.json"
    destination.write_text(json.dumps(results, indent=2) + "\n", encoding="utf-8")
    print(f"Results written to {destination}")
    return int(any(check["status"] == "failed" for check in suite.checks.values()))


if __name__ == "__main__":
    sys.exit(main())
