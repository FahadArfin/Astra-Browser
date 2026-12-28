"""Verify an explicit download restart through a saved source on isolated Windows."""

import argparse
from collections import Counter
from contextlib import closing, contextmanager
import hashlib
from http.server import ThreadingHTTPServer
import json
import os
from pathlib import Path
import secrets
import sqlite3
import sys
import tempfile
import threading
import time
from urllib.parse import urlsplit

from closing import IDCANCEL, IDOK, WM_COMMAND
from features import GW_OWNER
from isolated_checks import check_desktop
from smoke import VK_CONTROL, WM_CLOSE, SmokeFailure
from transfers import (
    CLOSE_ANYWAY, CLOSE_RACE_ERRORS, DOWNLOAD_PREFIX, WEBVIEW_OVERRIDES, DownloadCloseControls,
    TransferHandler, Transfers, local_downloads,
    require_new_download, verify_and_remove_download,
)
from wheel_live import IsolatedWheel


SOURCE = "/restart-download"
FIRST = "/first-attachment"
SECOND = "/fresh-attachment"
SAVE = "Save download source pages and close"
SAVE_TITLE = "Save download source pages?"
OPEN_TITLE = "Open saved download source?"
PAGE_TITLE = "Astra download restart fixture"
RESTART_ERRORS = (*CLOSE_RACE_ERRORS, sqlite3.Error)


class RestartServer(ThreadingHTTPServer):
    daemon_threads = True

    def __init__(self):
        self.ready = Counter()
        self.lock = threading.Lock()
        self.token = secrets.token_hex(16)
        self.first_name = f"Astra-Interrupted-{self.token}.txt"
        self.fresh_name = f"Astra-Fresh-{self.token}.txt"
        self.initial_bytes = f"Held fixture {self.first_name}\n".encode() * 4096
        self.fresh_bytes = f"Fresh fixture {self.fresh_name}\n".encode() * 2048
        self.interrupt = threading.Event()
        self.restarted = threading.Event()
        super().__init__(("127.0.0.1", 0), RestartHandler)

    def url(self, path):
        return f"http://127.0.0.1:{self.server_port}{path}"

    def mark(self, key):
        with self.lock:
            self.ready[key] += 1
            return self.ready[key]

    def count(self, key):
        with self.lock:
            return self.ready[key]

    def observed(self, key):
        return self.count(key) > 0


class RestartHandler(TransferHandler):
    def do_GET(self):
        server = self.server
        path = urlsplit(self.path).path
        if path == SOURCE:
            server.mark("source_requested")
            target = SECOND if server.restarted.is_set() else FIRST
            name = server.fresh_name if server.restarted.is_set() else server.first_name
            body = f"""<!doctype html><meta charset="utf-8">
<title>{PAGE_TITLE}</title><link rel="icon" href="data:,">
<iframe name="attachment" title="Attachment response" hidden></iframe>
<form action="{target}" target="attachment">
<input type="hidden" name="token" value="{server.token}">
<button type="submit">Download {name}</button></form>"""
            self.respond(200, "text/html; charset=utf-8", body.encode())
        elif path == FIRST:
            if (server.mark("initial_requested") != 1 or server.restarted.is_set()
                    or self.headers.get("Range") or self.path != f"{FIRST}?token={server.token}"):
                self.respond(410, "text/plain")
                return
            self.send_response(200)
            self.send_header("Content-Type", "text/plain")
            self.send_header("Content-Length", str(len(server.initial_bytes)))
            self.send_header("Cache-Control", "no-store")
            self.send_header("Content-Disposition", f'attachment; filename="{server.first_name}"')
            self.end_headers()
            try:
                self.connection.settimeout(5)
                self.wfile.write(server.initial_bytes[:DOWNLOAD_PREFIX])
                self.wfile.flush()
                server.mark("initial_prefix_sent")
                if not server.interrupt.wait(60):
                    server.mark("initial_gate_timed_out")
            except (ConnectionError, TimeoutError):
                server.mark("initial_disconnected")
        elif path == SECOND:
            if (server.mark("fresh_requested") != 1 or not server.restarted.is_set()
                    or self.headers.get("Range")
                    or self.path != f"{SECOND}?token={server.token}"):
                self.respond(412, "text/plain")
                return
            if self.respond(
                200, "text/plain; charset=utf-8", server.fresh_bytes,
                disposition=f'attachment; filename="{server.fresh_name}"',
            ):
                server.mark("fresh_served")
        else:
            self.respond(404, "text/plain")


@contextmanager
def serve():
    with RestartServer() as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield server
        finally:
            server.interrupt.set()
            server.shutdown()
            thread.join()


class DownloadRestart(Transfers):
    def complete(self, destination):
        server = self.server
        first = destination[0] / server.first_name
        fresh = destination[0] / server.fresh_name
        require_new_download(first)
        require_new_download(fresh)
        source = server.url(SOURCE)
        self.start(restore=False)
        (frame,) = self.wait("first owned browser frame", lambda: self.window_count(1))
        self.browser.navigate(frame, source)
        self.wait("fixture source page", lambda: self.on_source(frame, source))
        if local_downloads() != destination:
            raise SmokeFailure("The verified home Downloads folder changed before the test")
        self.wait("initial attachment button", lambda: self.invoke_download(
            frame, button=f"Download {server.first_name}"))
        self.wait("held attachment prefix", lambda: server.observed("initial_prefix_sent"))

        controls = DownloadCloseControls(self, frame)
        controls.press(ord("T"), VK_CONTROL)
        self.blank_tab(frame)
        self.browser.post(frame, WM_CLOSE)
        review = controls.owned_dialog("Closing may interrupt downloads")
        controls.select_row(review, SAVE)
        accept = controls.owned_dialog(SAVE_TITLE)
        self.browser.post(accept, WM_COMMAND, IDOK)
        if self.browser.process.wait(timeout=self.args.timeout) != 0:
            raise SmokeFailure("The first Astra process did not exit cleanly")
        if server.observed("initial_gate_timed_out"):
            raise SmokeFailure("The initial download completed its response wait before exit")
        self.check_reference(source)

        old_pid = self.browser.process.pid
        server.restarted.set()
        server.interrupt.set()
        self.start(restore=True)
        if self.browser.process.pid == old_pid:
            raise SmokeFailure("Expected a fresh Astra process")
        (frame,) = self.wait("restored owned browser frame", lambda: self.window_count(1))
        self.blank_tab(frame)
        controls = DownloadCloseControls(self, frame)
        expected = f"Open saved source page · {source}"
        controls.press(ord("J"), VK_CONTROL)
        controls.select_row(controls.owned_dialog("Downloads"), expected)
        confirmation = controls.owned_dialog(OPEN_TITLE)
        self.browser.post(confirmation, WM_COMMAND, IDCANCEL)
        self.wait("source confirmation to cancel", lambda: not self.browser.owns(confirmation))
        self.blank_tab(frame)
        if server.count("source_requested") != 1 or server.observed("fresh_requested"):
            raise SmokeFailure("Restart or canceling consent caused a request")

        controls.press(ord("J"), VK_CONTROL)
        controls.select_row(controls.owned_dialog("Downloads"), expected)
        confirmation = controls.owned_dialog(OPEN_TITLE)
        self.browser.post(confirmation, WM_COMMAND, IDOK)
        self.wait("reopened source document", lambda: self.on_source(frame, source)
                  and server.count("source_requested") == 2)
        if server.count("initial_requested") != 1 or server.observed("fresh_requested"):
            raise SmokeFailure("Opening the source page replayed an attachment")
        if local_downloads() != destination:
            raise SmokeFailure("The verified home Downloads folder changed before retry")
        require_new_download(fresh)
        self.wait("fresh attachment button", lambda: self.invoke_download(
            frame, button=f"Download {server.fresh_name}"))
        self.wait("fresh complete attachment", lambda: server.observed("fresh_served")
                  and self.verify_file(destination, fresh, server.fresh_bytes))
        self.check_attachment_counts()
        close_reviews = self.finish_restarted_session(frame, controls)
        self.check_attachment_counts()
        self.clean_interrupted_file(destination, first)
        return {
            "first_response_held_through_exit": True,
            "restarted_without_automatic_request": True,
            "cancel_kept_restored_tab": True,
            "fresh_bytes": len(server.fresh_bytes),
            "fresh_sha256": hashlib.sha256(server.fresh_bytes).hexdigest(),
            "attachment_requests": {"initial": 1, "fresh": 1},
            "verified_file_removed": True,
            "restarted_session_close_reviews": close_reviews,
        }

    def check_attachment_counts(self):
        server = self.server
        if server.count("initial_requested") != 1 or server.count("fresh_requested") != 1:
            raise SmokeFailure("Expected exactly one initial and one fresh attachment request")

    def finish_restarted_session(self, frame, controls):
        # The exact fresh file has already been checked and removed. The shell
        # can still request an edit review or briefly retain download activity.
        self.browser.post(frame, WM_CLOSE)
        deadline = time.monotonic() + self.args.timeout
        reviewed = set()
        titles = []
        while self.browser.process.poll() is None and time.monotonic() < deadline:
            try:
                for dialog in controls.windows():
                    if (controls.get_window(dialog, GW_OWNER) != frame
                            or controls.class_name(dialog) != "#32770"):
                        continue
                    title = controls.title(dialog)
                    key = (dialog, title)
                    if key in reviewed:
                        continue
                    if title == "Close pages?":
                        self.browser.post(dialog, WM_COMMAND, IDOK)
                    elif title == "Closing may interrupt downloads":
                        self.check_attachment_counts()
                        controls.select_row(dialog, CLOSE_ANYWAY)
                    else:
                        raise SmokeFailure(f"Unexpected dialog while closing restarted Astra: {title!r}")
                    reviewed.add(key)
                    titles.append(title)
            except (OSError, SmokeFailure):
                if self.browser.process.poll() is None:
                    raise
            time.sleep(0.05)
        if self.browser.process.poll() != 0:
            raise SmokeFailure(f"Restarted Astra did not exit cleanly after close reviews: {titles!r}")
        return titles

    def on_source(self, frame, source):
        return self.browser.state(frame) == (f"{PAGE_TITLE} — Astra", source)

    def check_reference(self, source):
        db = self.profile / "profiles" / "Default" / "session.sqlite3"
        with closing(sqlite3.connect(db.as_uri() + "?mode=ro", uri=True)) as connection:
            rows = connection.execute("SELECT * FROM download_sources").fetchall()
        if len(rows) != 1:
            raise SmokeFailure("The disposable session did not retain one source reference")
        tab_id, fingerprint, expires = rows[0]
        if (type(tab_id) is not int or tab_id <= 0
                or fingerprint != hashlib.sha256(source.encode()).digest()
                or not time.time() < expires <= time.time() + 7 * 86400):
            raise SmokeFailure("The stored reference has unexpected content or retention")

    @staticmethod
    def verify_file(destination, path, payload):
        if local_downloads() != destination:
            raise SmokeFailure("The verified home Downloads folder changed before file verification")
        return verify_and_remove_download(path, payload)

    def clean_interrupted_file(self, destination, path):
        try:
            size = path.lstat().st_size
        except FileNotFoundError:
            return
        if size not in (0, DOWNLOAD_PREFIX) or not self.verify_file(
            destination, path, self.server.initial_bytes[:size]
        ):
            raise SmokeFailure("The interrupted fixture file remained after shutdown")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--timeout", type=float, default=10)
    args = parser.parse_args()
    args.exe = args.exe.resolve()
    if sys.platform != "win32" or not args.exe.is_file() or not 0 < args.timeout < 60:
        parser.error("Run on Windows with an Astra executable and a timeout under 60 seconds")
    check_desktop()
    if any(os.environ.get(key) for key in WEBVIEW_OVERRIDES):
        parser.error("Run without WebView2 startup overrides")
    args.out.mkdir(parents=True, exist_ok=True)
    report = {"executable_sha256": hashlib.sha256(args.exe.read_bytes()).hexdigest()}
    with tempfile.TemporaryDirectory(prefix="astra-download-restart-", ignore_cleanup_errors=True) as root:
        with serve() as server:
            test = DownloadRestart(args, Path(root).resolve() / "profile", server)
            test.native = IsolatedWheel().native()
            try:
                report.update(status="passed", **test.complete(local_downloads()))
            except RESTART_ERRORS as error:
                report.update(status="failed", error=str(error))
            finally:
                server.interrupt.set()
                if test.browser is not None:
                    test.browser.cleanup()
                with server.lock:
                    report["fixture_events"] = dict(server.ready)
    (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(f"{report['status'].upper()}  saved download restart", flush=True)
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
