"""Verify native Filters settings for navigation, images and workers on loopback."""

import argparse
from collections import Counter
from contextlib import contextmanager
import ctypes
from ctypes import wintypes
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
import threading
from urllib.parse import urlsplit

from performance_settings import (
    START_FRESH,
    TAB_CONTROL,
    TCM_GETCURSEL,
    WM_COMMAND,
    WM_LBUTTONDOWN,
    WM_LBUTTONUP,
    SettingsBrowser,
)
from smoke import VK_CONTROL, WM_CLOSE, WM_SETTEXT, SmokeFailure, win_error
from wizard import IDOK, disposable_workspace, read_session


HOST = "127.0.0.1"
SETTINGS_TITLE = "Astra Browser Settings"
FILTERS_PANE = 5
BLOCKED_HOSTS = 160
VK_END = 0x23
PHASES = {"baseline", "blocked", "unblocked"}
WORKER_PHASES = PHASES | {"peer", "handoff"}
WORKERS = ("dedicated", "shared", "service")
IMAGE = (
    b'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1 1">'
    b'<rect width="1" height="1" fill="navy"/></svg>'
)


def worker_page(phase):
    return f"""<!doctype html><meta charset="utf-8">
<link rel="icon" href="data:,"><title>Workers {phase} pending</title>
<script>
function receive(endpoint, onerror = endpoint) {{
    return new Promise((resolve, reject) => {{
        endpoint.onmessage = event => resolve(event.data);
        endpoint.onmessageerror = reject;
        onerror.onerror = reject;
    }});
}}
async function serviceProbe() {{
    const url = '/service-script/{phase}';
    const registration = await navigator.serviceWorker.register(url, {{scope: url}});
    const worker = registration.active || registration.installing || registration.waiting;
    await new Promise((resolve, reject) => {{
        function ready() {{
            if (worker.state === 'activated') resolve();
            if (worker.state === 'redundant') reject();
        }}
        worker.addEventListener('statechange', ready);
        ready();
    }});
    const channel = new MessageChannel();
    const result = receive(channel.port1);
    worker.postMessage(null, [channel.port2]);
    return result;
}}
async function check() {{
    const dedicated = new Worker('/dedicated-script/{phase}');
    const shared = new SharedWorker('/shared-script/{phase}');
    const results = await Promise.all([receive(dedicated), receive(shared.port, shared), serviceProbe()]);
    document.title = 'Workers {phase} ' + results.join(' ');
}}
check().catch(() => document.title = 'Workers {phase} failed');
</script>""".encode()


def worker_script(worker, phase, port):
    start = {
        "dedicated": "probe(self);",
        "shared": "self.onconnect = event => probe(event.ports[0]);",
        "service": "self.onmessage = event => event.waitUntil(probe(event.ports[0]));",
    }[worker]
    return f"""async function probe(port) {{
    const url = 'http://{HOST}:{port}/{worker}-fetch/{phase}';
    const response = await fetch(url, {{cache: 'no-store'}}).catch(() => null);
    port.postMessage(response?.ok ? 'loaded' : 'rejected');
}}
{start}""".encode()


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        target = urlsplit(self.path)
        port = self.server.server_port
        if target.netloc and target.netloc not in (f"{HOST}:{port}", f"localhost:{port}"):
            self.send_error(404)
            return
        _, _, route = target.path.partition("/")
        kind, _, phase = route.partition("/")
        if kind == "document" and phase in PHASES:
            body = f"""<!doctype html><meta charset="utf-8">
<link rel="icon" href="data:,"><title>Filter {phase} pending</title>
<p>Loopback filter fixture</p><script>
const image = new Image();
image.onload = () => document.title = 'Filter {phase} loaded';
image.onerror = () => document.title = 'Filter {phase} rejected';
image.src = '/image/{phase}';
document.body.appendChild(image);
</script>""".encode()
            content_type = "text/html; charset=utf-8"
        elif kind == "image" and phase in PHASES:
            body, content_type = IMAGE, "image/svg+xml"
        elif kind == "workers" and phase in WORKER_PHASES:
            body, content_type = worker_page(phase), "text/html; charset=utf-8"
        elif kind in {f"{worker}-script" for worker in WORKERS} and phase in WORKER_PHASES:
            body = worker_script(kind.removesuffix("-script"), phase, port)
            content_type = "text/javascript; charset=utf-8"
        elif kind in {f"{worker}-fetch" for worker in WORKERS} and phase in WORKER_PHASES:
            body, content_type = b"worker fetch", "text/plain; charset=utf-8"
        else:
            self.send_error(404)
            return
        with self.server.lock:
            self.server.hits[(kind, phase)] += 1
        self.send_response(200)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.send_header("Access-Control-Allow-Origin", "*")
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


@contextmanager
def fixture():
    with ThreadingHTTPServer((HOST, 0), Handler) as server:
        server.lock = threading.Lock()
        server.hits = Counter()
        worker = threading.Thread(target=server.serve_forever, daemon=True)
        worker.start()
        try:
            yield server
        finally:
            server.shutdown()
            worker.join()


class FiltersBrowser(SettingsBrowser):
    def set_filter(self, value):
        self.menu_command("s")
        dialog = self.dialog(SETTINGS_TITLE)
        tabs = self.control(dialog, TAB_CONTROL)
        self.key(tabs, VK_END)
        bounds = wintypes.RECT()
        if not self.native.window_rect(tabs, ctypes.byref(bounds)):
            raise win_error("GetWindowRect")
        width = bounds.right - bounds.left
        y = max(1, width // 58)
        for percent in (64, 67, 70, 73, 76, 79, 82, 85, 88, 91, 94, 97, 61, 58, 55):
            if self.scalar(tabs, TCM_GETCURSEL) == FILTERS_PANE:
                break
            point = (y << 16) | round(width * percent / 100)
            self.scalar(tabs, WM_LBUTTONDOWN, 1, point)
            self.scalar(tabs, WM_LBUTTONUP, 0, point)
        if self.scalar(tabs, TCM_GETCURSEL) != FILTERS_PANE:
            raise SmokeFailure("Could not select the Filters settings tab")
        edit = self.control(dialog, BLOCKED_HOSTS)
        if not self.send(edit, WM_SETTEXT, 0, ctypes.create_unicode_buffer(value)):
            raise SmokeFailure("The Filters settings field rejected the test value")
        if self.edit_text(edit) != value:
            raise SmokeFailure("The Filters settings field did not contain the requested value")
        self.post(dialog, WM_COMMAND, IDOK)
        self.wait("Filters settings to apply", lambda: dialog not in self.owned_windows())

    def check_phase(self, frame, server, phase, outcome):
        url = f"http://{HOST}:{server.server_port}/document/{phase}"
        titles = {f"Filter {phase} {event} \u2014 Astra": event for event in ("loaded", "rejected")}
        self.navigate(frame, url)

        def image_event():
            title, address = self.state(frame) or (None, None)
            return titles.get(title) if address == url else None

        event = self.wait(f"{phase} browser outcome", image_event)
        with server.lock:
            documents = server.hits[("document", phase)]
            images = server.hits[("image", phase)]
        if event != outcome or documents != 1 or images != int(outcome == "loaded"):
            raise SmokeFailure(f"Unexpected {phase} result: image {event}, {documents} documents, {images} images")
        return {"document_requests": documents, "image_requests": images, "image_event": event}

    def check_workers(self, frame, server, phase, outcome):
        # Worker bootstraps live on the allowed localhost origin. Only the
        # fetches target the blocked IP, so a script load failure cannot pass.
        url = f"http://localhost:{server.server_port}/workers/{phase}"
        prefix = f"Workers {phase} "
        suffix = " \u2014 Astra"
        self.navigate(frame, url)

        def worker_events():
            title, address = self.state(frame) or (None, None)
            if address == url and title.startswith(prefix) and title.endswith(suffix):
                result = title.removeprefix(prefix).removesuffix(suffix)
                if result != "pending":
                    return result.split()
            return None

        results = self.wait(f"{phase} worker fetch outcomes", worker_events)
        with server.lock:
            scripts = {worker: server.hits[(f"{worker}-script", phase)] for worker in WORKERS}
            fetches = {worker: server.hits[(f"{worker}-fetch", phase)] for worker in WORKERS}
        if (
            results != [outcome] * len(WORKERS)
            or any(count != 1 for count in scripts.values())
            or any(count != int(outcome == "loaded") for count in fetches.values())
        ):
            raise SmokeFailure(f"Unexpected {phase} worker results: {results}, scripts {scripts}, fetches {fetches}")
        return {"worker_events": dict(zip(WORKERS, results)), "script_requests": scripts, "fetch_requests": fetches}


def run(exe, out, timeout, checks):
    with disposable_workspace() as workspace, fixture() as server:
        profile = workspace / "data"
        database = profile / "profiles" / "Default" / "session.sqlite3"
        browser = FiltersBrowser(exe, profile, out, server.server_port, timeout)
        try:
            browser.click_task(browser.dialog("Astra setup"), START_FRESH)
            frame = browser.wait("one Astra window with an address field", lambda: next(
                (hwnd for hwnd in browser.frames() if browser.address(hwnd)), None
            ))

            def saved_hosts():
                result = read_session(database)
                if result and (0, 0, 0) in result[0]:
                    return result[0][(0, 0, 0)].get("blocked_hosts", [])
                return None

            checks["baseline"] = browser.check_phase(frame, server, "baseline", "loaded")
            checks["workers_baseline"] = browser.check_workers(frame, server, "baseline", "loaded")
            browser.set_filter(HOST)
            browser.wait("persisted blocked host", lambda: saved_hosts() == [HOST])
            checks["blocked"] = browser.check_phase(frame, server, "blocked", "rejected")
            checks["workers_blocked"] = browser.check_workers(frame, server, "blocked", "rejected")
            browser.key(frame, ord("N"), VK_CONTROL)
            peer = browser.wait("a second Astra window", lambda: next(
                (hwnd for hwnd in browser.frames() if hwnd != frame and browser.address(hwnd)), None
            ))
            checks["workers_peer"] = browser.check_workers(peer, server, "peer", "rejected")
            browser.post(frame, WM_CLOSE)
            browser.wait("first Astra window to close", lambda: frame not in browser.frames())
            checks["workers_handoff"] = browser.check_workers(peer, server, "handoff", "rejected")
            browser.set_filter("")
            browser.wait("persisted empty host list", lambda: saved_hosts() == [])
            checks["unblocked"] = browser.check_phase(peer, server, "unblocked", "loaded")
            checks["workers_unblocked"] = browser.check_workers(peer, server, "unblocked", "loaded")
            browser.exit_cleanly()
        finally:
            browser.cleanup()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--timeout", type=float, default=30)
    args = parser.parse_args()
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    if sys.platform != "win32" or not args.exe.is_file() or not 0 < args.timeout < float("inf"):
        parser.error("Run on Windows with an existing Astra executable and a finite positive timeout")
    args.out.mkdir(parents=True, exist_ok=True)
    with args.exe.open("rb") as executable:
        checksum = hashlib.file_digest(executable, "sha256").hexdigest()
    checks = {}
    report = {"executable": str(args.exe), "sha256": checksum, "checks": checks}
    try:
        run(args.exe, args.out, args.timeout, checks)
        report["status"] = "passed"
        print("PASS  Filters allowed navigation, blocked image and worker fetches, and transferred the worker filter on close.")
    except (OSError, SmokeFailure, sqlite3.Error, subprocess.SubprocessError) as error:
        report.update(status="failed", error=str(error))
        print(f"FAIL  {error}", file=sys.stderr)
    (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
