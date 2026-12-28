"""Verify the opt-in tracker preset and a site exception on an isolated desktop."""

import argparse
from collections import Counter
from contextlib import contextmanager
import ctypes
from ctypes import wintypes
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import threading

from content_filter import IMAGE
from isolated_checks import check_desktop
from performance_settings import (
    CB_ERR,
    CB_SELECTSTRING,
    SETTINGS_TITLE,
    START_FRESH,
    TAB_CONTROL,
    TCM_GETCURSEL,
    WM_COMMAND,
    WM_LBUTTONDOWN,
    WM_LBUTTONUP,
    SettingsBrowser,
)
from smoke import SmokeFailure, WM_SETTEXT, win_error
from wizard import BM_CLICK, IDOK, assert_equal, disposable_workspace, read_session


HOST = "127.0.0.1"
TRACKER_HOST = "sc.omtrdc.net"
PHASES = {"off": "loaded", "on": "rejected", "exception": "loaded"}
PRIVACY_PANE = 3
TRACKING_PREVENTION = 140
BLOCK_KNOWN_TRACKERS = 162
TRACKER_EXCEPTIONS = 163


def page(phase, image_url):
    return f"""<!doctype html><meta charset="utf-8">
<link rel="icon" href="data:,"><title>Tracker preset {phase} pending</title>
<p>Loopback tracker preset fixture</p><script>
const image = new Image();
image.crossOrigin = 'anonymous';
image.referrerPolicy = 'origin';
image.onload = () => document.title = 'Tracker preset {phase} loaded';
image.onerror = () => document.title = 'Tracker preset {phase} rejected';
image.src = {json.dumps(image_url)};
document.body.appendChild(image);
</script>""".encode("utf-8")


class FixtureHandler(BaseHTTPRequestHandler):
    def do_CONNECT(self):
        self.send_error(403)

    def do_GET(self):
        server = self.server
        authority = self.headers.get("Host")
        if authority == server.authority:
            path = self.path.removeprefix(server.origin)
            phase = server.documents.get(path)
            if phase is not None:
                self.respond("document", phase, page(phase, server.image_url(phase)), "text/html")
                return
        if authority == server.tracker_authority:
            phase = server.images.get(self.path)
            if phase is not None:
                self.respond("image", phase, IMAGE, "image/svg+xml")
                return
        self.send_error(403)

    def respond(self, kind, phase, body, content_type):
        with self.server.lock:
            self.server.hits[(kind, phase)] += 1
        self.send_response(200)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.send_header("Access-Control-Allow-Origin", self.server.origin)
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_):
        pass


class FixtureServer(ThreadingHTTPServer):
    def __init__(self):
        super().__init__((HOST, 0), FixtureHandler)
        self.authority = f"{HOST}:{self.server_port}"
        self.origin = f"http://{self.authority}"
        self.tracker_authority = f"{TRACKER_HOST}:{self.server_port}"
        self.documents = {f"/document/{phase}": phase for phase in PHASES}
        self.images = {self.image_url(phase): phase for phase in PHASES}
        self.hits = Counter()
        self.lock = threading.Lock()

    def image_url(self, phase):
        return f"http://{self.tracker_authority}/tracker-preset/{phase}.svg"


@contextmanager
def fixture():
    # This loopback proxy serves its own files and rejects CONNECT and unknown URLs.
    with FixtureServer() as server:
        worker = threading.Thread(target=server.serve_forever, args=(0.05,), daemon=True)
        worker.start()
        try:
            yield server
        finally:
            server.shutdown()
            worker.join()


class TrackerBrowser(SettingsBrowser):
    def privacy(self):
        self.menu_command("s")
        dialog = self.dialog(SETTINGS_TITLE)
        tabs = self.control(dialog, TAB_CONTROL)
        bounds = wintypes.RECT()
        if not self.native.window_rect(tabs, ctypes.byref(bounds)):
            raise win_error("GetWindowRect")
        width = bounds.right - bounds.left
        y = max(1, width // 58)
        for percent in (56, 53, 59, 50, 62, 47, 65, 44, 68, 41, 71):
            if self.scalar(tabs, TCM_GETCURSEL) == PRIVACY_PANE:
                break
            point = (y << 16) | round(width * percent / 100)
            self.scalar(tabs, WM_LBUTTONDOWN, 1, point)
            self.scalar(tabs, WM_LBUTTONUP, 0, point)
        assert_equal(self.scalar(tabs, TCM_GETCURSEL), PRIVACY_PANE, "Privacy tab selection")
        return dialog

    def save_privacy(self, previous, enabled, exception):
        dialog = self.privacy()
        checkbox = self.control(dialog, BLOCK_KNOWN_TRACKERS)
        edit = self.control(dialog, TRACKER_EXCEPTIONS)
        assert_equal(self.checkbox_state(checkbox), previous, "Previous tracker preset state")
        assert_equal(self.edit_text(edit), "", "Previous tracker exception field")
        # Keep WebView2's own tracking prevention out of the comparison.
        tracking = self.control(dialog, TRACKING_PREVENTION)
        if self.send(tracking, CB_SELECTSTRING, CB_ERR, ctypes.create_unicode_buffer("Off")) == CB_ERR:
            raise SmokeFailure("Tracking prevention's Off option is unavailable")
        if enabled != previous:
            self.post(checkbox, BM_CLICK)
            self.wait("the Tracker preset checkbox to toggle", lambda: self.checkbox_state(checkbox) == enabled)
        if exception:
            if not self.send(edit, WM_SETTEXT, 0, ctypes.create_unicode_buffer(exception)):
                raise SmokeFailure("Astra rejected the tracker exception text")
            assert_equal(self.edit_text(edit), exception, "Entered tracker exception")
        self.post(dialog, WM_COMMAND, IDOK)
        self.wait("Privacy settings to save", lambda: dialog not in self.owned_windows())

    def check_phase(self, frame, server, phase, result):
        url = f"{server.origin}/document/{phase}"
        titles = {f"Tracker preset {phase} {event} — Astra": event
                  for event in ("loaded", "rejected")}
        self.navigate(frame, url)

        def image_event():
            title, address = self.state(frame) or (None, None)
            return titles.get(title) if address == url else None

        event = self.wait(f"the {phase} image result", image_event)
        with server.lock:
            result.update(
                image_event=event,
                document_requests=server.hits[("document", phase)],
                tracker_requests=server.hits[("image", phase)],
            )
        expected = PHASES[phase]
        assert_equal(result["image_event"], expected, f"{phase} image event")
        assert_equal(result["document_requests"], 1, f"{phase} document requests")
        assert_equal(result["tracker_requests"], int(expected == "loaded"), f"{phase} tracker requests")


def run(exe, out, timeout, checks):
    if "ASTRA_DIAGNOSTIC_DESKTOP" not in os.environ:
        raise SmokeFailure("Run this fixture through the isolated desktop runner")
    check_desktop()
    if os.environ.get("WEBVIEW2_USER_DATA_FOLDER"):
        raise SmokeFailure("Clear WEBVIEW2_USER_DATA_FOLDER for this disposable-profile fixture")

    with disposable_workspace() as workspace, fixture() as server:
        profile = workspace / "data"
        database = profile / "profiles" / "Default" / "session.sqlite3"
        browser = TrackerBrowser(exe, profile, out, server.server_port, timeout)
        try:
            browser.click_task(browser.dialog("Astra setup"), START_FRESH)
            frame = browser.wait("an Astra window with an address field", lambda: next(
                (hwnd for hwnd in browser.frames() if browser.address(hwnd)), None
            ))

            def persisted(expected):
                snapshot = read_session(database)
                row = snapshot[0].get((0, 0, 0), {}) if snapshot else {}
                return all(row.get(key) == value for key, value in expected.items())

            enabled = False
            for phase in PHASES:
                previous, enabled = enabled, phase != "off"
                site_rules = {server.origin: [TRACKER_HOST]} if phase == "exception" else {}
                exception = f"{server.origin} {TRACKER_HOST}" if site_rules else ""
                expected = {
                    "tracking": "Off",
                    "blocked_hosts": [],
                    "block_known_trackers": enabled,
                    "tracker_exceptions": [],
                    "tracker_site_exceptions": site_rules,
                }
                browser.save_privacy(previous, enabled, exception)
                browser.wait(f"persisted {phase} Privacy settings", lambda: persisted(expected))
                result = checks[phase] = {"settings": expected}
                browser.check_phase(frame, server, phase, result)
            browser.exit_cleanly()
        finally:
            browser.cleanup()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--timeout", type=float, default=6)
    args = parser.parse_args()
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    if sys.platform != "win32" or not args.exe.is_file() or not 0 < args.timeout < float("inf"):
        parser.error("Run on Windows with an existing Astra executable and a finite positive timeout")
    args.out.mkdir(parents=True, exist_ok=True)
    with args.exe.open("rb") as executable:
        checksum = hashlib.file_digest(executable, "sha256").hexdigest()
    checks = {}
    report = {
        "executable": str(args.exe),
        "sha256": checksum,
        "tracker_host": TRACKER_HOST,
        "checks": checks,
    }
    try:
        run(args.exe, args.out, args.timeout, checks)
        report["status"] = "passed"
        print("PASS  Verified the tracker preset off, on and with an exact-site exception.")
    except (OSError, RuntimeError, SmokeFailure, sqlite3.Error, subprocess.SubprocessError) as error:
        report.update(status="failed", error=str(error))
        print(f"FAIL  {error}", file=sys.stderr)
    (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
