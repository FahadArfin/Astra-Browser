"""Check tab history and pinning through Astra's manual memory reclaim.

python -B tests/reclaim_history.py --exe target/release/astra.exe
"""

import argparse
from collections import Counter
from contextlib import closing
import ctypes
from ctypes import wintypes
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import sqlite3
import sys
from threading import Lock, Thread
import time

from tabflows import mouse_coordinates, tab_slots

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "benchmarks"))
import runner  # noqa: E402


PINNED, FIRST, MIDDLE, LAST, CONTROL, FOREGROUND = (
    "/pinned",
    "/first",
    "/middle",
    "/last",
    "/control",
    "/foreground",
)
PAGES = (PINNED, FIRST, MIDDLE, LAST, CONTROL, FOREGROUND)
START_TABS = (PINNED, FIRST, CONTROL)
CTRL, SHIFT = 0x11, 0x10


def caption(path, visit):
    return f"Reclaim history {path} visit {visit}"


class Fixture(BaseHTTPRequestHandler):
    def handle(self):
        try:
            super().handle()
        except ConnectionResetError:
            # WebView2 can cancel an unused speculative loopback connection.
            pass

    def log_message(self, *_):
        pass

    def do_GET(self):
        if self.path not in PAGES:
            self.send_error(404)
            return
        with self.server.lock:
            self.server.hits[self.path] += 1
            visit = self.server.hits[self.path]
        label = caption(self.path, visit)
        body = f"<!doctype html><title>{label}</title><h1>{label}</h1>".encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def pin_first(job, frame, profile, url, expect):
    user = ctypes.WinDLL("user32", use_last_error=True)
    hwnd, rect, point = wintypes.HWND, wintypes.RECT, wintypes.POINT
    client_rect = runner.define(user, "GetClientRect", [hwnd, ctypes.POINTER(rect)])
    dpi_for_window = runner.define(user, "GetDpiForWindow", [hwnd], wintypes.UINT)
    client_to_screen = runner.define(
        user, "ClientToScreen", [hwnd, ctypes.POINTER(point)]
    )
    bounds = rect()
    dpi = dpi_for_window(frame)
    if not dpi or not client_rect(frame, ctypes.byref(bounds)):
        raise ctypes.WinError(ctypes.get_last_error())
    left, width, y = tab_slots(bounds.right - bounds.left, dpi, len(START_TABS))[0]
    screen = point(left + width // 2, y)
    if not client_to_screen(frame, ctypes.byref(screen)):
        raise ctypes.WinError(ctypes.get_last_error())
    if not job.post_owned(
        frame, 0x007B, frame, mouse_coordinates((screen.x, screen.y))
    ):
        raise RuntimeError("Could not open the owned tab context menu")

    def owned_popup():
        matches = []
        pid = job.process.pid

        @job.api.callback
        def visit(window, _):
            if (
                job.api.pid(window) == pid
                and job.api.visible(window)
                and job.api.class_name(window) == "#32768"
            ):
                matches.append(window)
            return True

        if not job.api.enum_windows(visit, 0):
            raise ctypes.WinError(ctypes.get_last_error())
        return matches[0] if len(matches) == 1 else None

    menu = expect("the owned native tab context menu", owned_popup)
    if not job.post_owned(menu, 0x0102, ord("p"), 1):  # &Pin tab mnemonic
        raise RuntimeError("Could not select Pin tab from the owned menu")

    def pinned():
        db = profile / "profiles" / "Default" / "session.sqlite3"
        if not db.is_file():
            return False
        with closing(
            sqlite3.connect(db.as_uri() + "?mode=ro", uri=True, timeout=0.05)
        ) as conn:
            rows = conn.execute(
                "SELECT payload FROM session_rows WHERE kind = 4 AND owner = 0"
            )
            for (payload,) in rows:
                tab = json.loads(payload)
                if tab["url"] == url and tab["pinned"]:
                    return True
        return False

    expect("the fixture tab committed as pinned", pinned)


def check(job, server, profile, report):
    deadline = job.started + 8
    base = f"http://127.0.0.1:{server.server_port}"

    def requests():
        with server.lock:
            return dict(server.hits)

    def expect(description, condition):
        result = runner.wait_for(condition, deadline - time.perf_counter(), 0.025)
        if not result:
            raise RuntimeError(
                f"Expected {description}. Fixture requests: {requests()}"
            )
        return result

    frame = expect("an owned Astra window", lambda: job.main_window("Astra"))

    def on_page(path, visit):
        return (
            requests().get(path) == visit
            and job.owned_title(frame) == caption(path, visit) + " — Astra"
        )

    def page(path, visit=1):
        expect(caption(path, visit), lambda: on_page(path, visit))

    def select(key, path, visit=1):
        job.key(frame, key, (CTRL,))
        page(path, visit)

    page(PINNED)
    pin_first(job, frame, profile, base + PINNED, expect)
    report["pin_verified"] = True
    select(0x09, FIRST)  # Ctrl+Tab
    for path in (MIDDLE, LAST):
        job.astra_navigate(frame, base + path)
        page(path)
    select(0x09, CONTROL)
    job.key(frame, ord("T"), (CTRL,))
    expect("a native new tab", lambda: job.owned_title(frame) == "New tab — Astra")
    job.astra_navigate(frame, base + FOREGROUND)
    page(FOREGROUND)

    initial = dict.fromkeys(PAGES, 1)
    report["before"] = requests()
    if report["before"] != initial:
        raise RuntimeError("Expected exactly one initial request for every page")
    job.key(frame, 0x77, (CTRL, SHIFT))  # Ctrl+Shift+F8
    time.sleep(0.65)  # Allow the asynchronous reclaim probes to finish.
    page(FOREGROUND)
    report["before_reselect"] = requests()
    if report["before_reselect"] != initial:
        raise RuntimeError("A page reloaded before reselection")

    select(ord("3"), CONTROL, 2)
    select(ord("1"), PINNED)
    select(0x09, LAST)
    report["after_reselect"] = requests()
    if report["after_reselect"] != {**initial, CONTROL: 2}:
        raise RuntimeError("Expected only the single-entry control tab to reload")

    for path in (MIDDLE, FIRST):
        job.key(frame, 0xA6)  # BrowserBack
        expect(f"Back to {path}", lambda: on_page(path, 1) or on_page(path, 2))
    report["after_back"] = requests()
    # Back may use WebView2's back-forward cache. Reload the reached page for
    # a fresh server response that confirms which document is selected.
    job.key(frame, 0x74)  # F5
    first_visit = report["after_back"][FIRST] + 1
    page(FIRST, first_visit)
    report["final"] = requests()
    if report["final"] != {
        **initial,
        CONTROL: 2,
        MIDDLE: report["after_back"][MIDDLE],
        FIRST: first_visit,
    }:
        raise RuntimeError("Unexpected navigation while following tab history")


def run(exe, report):
    with exe.open("rb") as stream:
        report.update(exe=str(exe), sha256=runner.hashlib_file(stream))
    browser = runner.Browser("Astra", exe, runner.browser_version(exe))
    runner.verify_profile_policy(browser)
    profile = runner.disposable_profile()
    try:
        with ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as server:
            server.lock = Lock()
            server.hits = Counter()
            urls = [
                f"http://127.0.0.1:{server.server_port}{path}" for path in START_TABS
            ]
            argv, env = runner.browser_command(browser, profile, urls, "fresh")
            worker = Thread(target=server.serve_forever, args=(0.05,), daemon=True)
            worker.start()
            try:
                with runner.Job(runner.Windows(), argv, env) as job:
                    check(job, server, profile, report)
            finally:
                server.shutdown()
                worker.join()
    finally:
        report["profile_removed"] = runner.remove_profile(profile)
    if not report["profile_removed"]:
        raise RuntimeError(f"Could not remove the disposable profile {profile}")


def main():
    started = time.perf_counter()
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=Path("out/reclaim-history"))
    args = parser.parse_args()
    exe = args.exe.resolve(strict=True)
    args.out.mkdir(parents=True, exist_ok=True)
    report = {"status": "failed", "action": "Ctrl+Shift+F8"}
    try:
        run(exe, report)
        report["status"] = "passed"
    except Exception as error:
        report["error"] = str(error)
        raise
    finally:
        report["seconds"] = round(time.perf_counter() - started, 3)
        (args.out / "results.json").write_text(
            json.dumps(report, indent=2) + "\n", encoding="utf-8"
        )
    print(f"Manual reclaim history passed in {report['seconds']:.2f}s")


if __name__ == "__main__":
    main()
