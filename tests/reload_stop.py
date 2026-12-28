"""Verify Astra's toolbar stops an in-flight page and reloads the same URL.

python -B tests/reload_stop.py --exe target/release/astra.exe --out out/reload-stop
"""

import argparse
from contextlib import contextmanager
import ctypes
from ctypes import wintypes
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import select
import subprocess
import sys
import tempfile
from threading import Event, Lock, Thread
import time
from unittest.mock import patch

from smoke import Browser, Native, SmokeFailure, bind, win_error
from tabflows import MK_LBUTTON, WM_LBUTTONDOWN, WM_LBUTTONUP, mouse_coordinates


PAGE = "/reload-stop"
HELD = "/held.js"
READY = "/fresh-loaded"
FIRST_TITLE = "Astra Stop Fixture"
FRESH_TITLE = "Astra Reload Fixture Fresh Visit"


class FixtureHandler(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def headers_for(self, content_type, length, status=200):
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(length))
        self.send_header("Cache-Control", "no-store")
        self.send_header("Connection", "close")
        self.end_headers()

    def do_GET(self):
        if self.path == PAGE:
            with self.server.lock:
                self.server.visits += 1
                visit = self.server.visits
            title = FIRST_TITLE if visit == 1 else FRESH_TITLE
            script = (
                f'<script src="{HELD}"></script>'
                if visit == 1
                else f"""<script>
                    window.addEventListener('load', () =>
                        fetch('{READY}?visit={visit}', {{ cache: 'no-store' }}),
                        {{ once: true }});
                    </script>"""
            )
            body = (
                f'<!doctype html><meta charset="utf-8"><title>{title}</title>'
                f'<link rel="icon" href="data:,"><h1>{title}</h1>{script}'
            ).encode("utf-8")
            self.headers_for("text/html; charset=utf-8", len(body))
            self.wfile.write(body)
        elif self.path == HELD:
            self.hold_script()
        elif self.path == f"{READY}?visit=2":
            with self.server.lock:
                self.server.fresh_beacons += 1
            self.headers_for("text/plain", 0, status=204)
        else:
            self.send_error(404)

    def hold_script(self):
        # The first page commits its title, but the parser-blocking script
        # never receives its full body. Only a client close can end the wait.
        fragment = b"/* This response remains pending. "
        self.headers_for("application/javascript", len(fragment) + 2)
        self.wfile.write(fragment)
        self.wfile.flush()
        with self.server.lock:
            self.server.held_requests += 1
        while not self.server.finished.is_set():
            readable, _, _ = select.select([self.connection], [], [], 0.05)
            if not readable:
                continue
            try:
                if self.connection.recv(1):
                    continue
                outcome = "eof"
            except ConnectionResetError:
                outcome = "reset"
            with self.server.lock:
                self.server.cancelled_at = time.monotonic()
                self.server.cancelled_by = outcome
            return


class FixtureServer(ThreadingHTTPServer):
    daemon_threads = True

    def __init__(self):
        super().__init__(("127.0.0.1", 0), FixtureHandler)
        self.url = f"http://127.0.0.1:{self.server_port}{PAGE}"
        self.lock = Lock()
        self.finished = Event()
        self.visits = self.held_requests = self.fresh_beacons = 0
        self.cancelled_at = self.cancelled_by = None

    def snapshot(self):
        with self.lock:
            return {
                "page_requests": self.visits,
                "held_script_requests": self.held_requests,
                "held_connection_closed_by": self.cancelled_by,
                "fresh_load_beacons": self.fresh_beacons,
            }


@contextmanager
def loopback_fixture():
    with FixtureServer() as server:
        thread = Thread(
            target=server.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True
        )
        thread.start()
        try:
            yield server
        finally:
            server.finished.set()
            server.shutdown()
            thread.join()


def toolbar_point(browser, frame):
    browser.require_owned(frame)
    user32 = ctypes.WinDLL("user32.dll", use_last_error=True)
    dpi = bind(user32, "GetDpiForWindow", wintypes.UINT, wintypes.HWND)(frame)
    if not dpi:
        raise win_error("GetDpiForWindow")
    get_client_rect = bind(
        user32,
        "GetClientRect",
        wintypes.BOOL,
        wintypes.HWND,
        ctypes.POINTER(wintypes.RECT),
    )
    bounds = wintypes.RECT()
    if not get_client_rect(frame, ctypes.byref(bounds)):
        raise win_error("GetClientRect")

    def pixels(dip):
        return (dip * dpi + 48) // 96

    # In the default horizontal toolbar, Forward is hidden below 390 DIP.
    if bounds.right < pixels(255):
        raise SmokeFailure("Astra's toolbar is too narrow to show Reload/Stop")
    slot = 2 if bounds.right >= pixels(390) else 1
    side = pixels(34)
    return (
        pixels(8) + slot * (side + pixels(2)) + side // 2,
        pixels(40) + pixels(46) // 2,
    )


def verify(browser, server, deadline, report):
    def wait(description, check):
        while time.monotonic() < deadline:
            browser.ensure_running()
            if result := check():
                return result
            time.sleep(0.025)
        raise SmokeFailure(f"Timed out waiting for {description}. {server.snapshot()}")

    def owned_frame():
        frames = browser.frames()
        if len(frames) == 1 and browser.address(frames[0]):
            return frames[0]
        return None

    frame = wait("one owned Astra frame with an address edit", owned_frame)
    wait(
        "an empty new tab", lambda: browser.state(frame) == ("New tab \u2014 Astra", "")
    )
    browser.navigate(frame, server.url)
    first = (f"{FIRST_TITLE} \u2014 Astra", server.url)
    pending = {
        "page_requests": 1,
        "held_script_requests": 1,
        "held_connection_closed_by": None,
        "fresh_load_beacons": 0,
    }
    wait(
        "the first document title and an incomplete script response",
        lambda: server.snapshot() == pending and browser.state(frame) == first,
    )
    report["before_stop"] = {"title": first[0], "address": first[1], **pending}

    point = toolbar_point(browser, frame)
    report["toolbar_client_point"] = point
    where = mouse_coordinates(point)

    def click():
        browser.post(frame, WM_LBUTTONDOWN, MK_LBUTTON, where)
        browser.post(frame, WM_LBUTTONUP, 0, where)

    stop_posted = time.monotonic()
    click()

    def stopped():
        with server.lock:
            cancelled_at = server.cancelled_at
        # The network process can close the socket before Astra handles
        # NavigationCompleted and changes the shared toolbar target.
        return cancelled_at and time.monotonic() - cancelled_at >= 0.15

    wait("Stop to cancel the held script on the client", stopped)
    stopped_state = server.snapshot()
    if (
        server.cancelled_at < stop_posted
        or stopped_state
        != {**pending, "held_connection_closed_by": server.cancelled_by}
        or browser.state(frame) != first
    ):
        raise SmokeFailure(
            f"Unexpected document or fixture state after Stop: {stopped_state}"
        )
    report["after_stop"] = {"title": first[0], "address": first[1], **stopped_state}
    report["checks"].append(
        "Stop cancelled the pending response and kept the committed page"
    )

    click()
    fresh = (f"{FRESH_TITLE} \u2014 Astra", server.url)
    reloaded = {**stopped_state, "page_requests": 2, "fresh_load_beacons": 1}
    wait(
        "Reload to fetch the same URL and finish loading a fresh document",
        lambda: server.snapshot() == reloaded and browser.state(frame) == fresh,
    )
    report["after_reload"] = {"title": fresh[0], "address": fresh[1], **reloaded}
    report["checks"].append(
        "Reload fetched the same URL and the fresh document reached load"
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--out", type=Path, default=Path("out/reload-stop"))
    parser.add_argument("--timeout", type=float, default=5.0)
    args = parser.parse_args()
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    if sys.platform != "win32" or not args.exe.is_file():
        parser.error("Provide an existing Windows Astra executable")
    if not 0 < args.timeout < float("inf"):
        parser.error("--timeout must be finite and positive")
    args.out.mkdir(parents=True, exist_ok=True)
    with args.exe.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()

    started = time.monotonic()
    report = {"executable": str(args.exe), "sha256": digest, "checks": []}
    try:
        with (
            tempfile.TemporaryDirectory(
                prefix="astra-reload-stop-", ignore_cleanup_errors=True
            ) as profile,
            loopback_fixture() as server,
        ):
            native = Native()
            env = {
                key: value
                for key, value in os.environ.items()
                if not key.upper().startswith("WEBVIEW2_")
            }
            env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = (
                "--disable-background-networking "
                f"--proxy-server=http://127.0.0.1:{server.server_port}"
            )
            deadline = time.monotonic() + args.timeout
            with patch.dict(os.environ, env, clear=True):
                browser = Browser(
                    native, args.exe, Path(profile), args.out, restore=False
                )
            try:
                verify(browser, server, deadline, report)
            finally:
                report["fixture"] = server.snapshot()
                browser.cleanup()
        report["status"] = "passed"
    except (OSError, SmokeFailure, subprocess.SubprocessError) as error:
        report.update(status="failed", failure=str(error))
        print(f"FAIL  {error}", file=sys.stderr)

    report["seconds"] = round(time.monotonic() - started, 3)
    (args.out / "results.json").write_text(
        json.dumps(report, indent=2) + "\n", encoding="utf-8"
    )
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
