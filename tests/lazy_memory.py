"""Verify startup of 257 restored tabs in an isolated Astra job on Windows.

    python -B tests/lazy_memory.py --exe target/release/astra.exe --out out/lazy-memory

Only the selected fixture should make an HTTP request on restore. After
measuring private working set and private commit, check that the last tab loads
on selection and that returning to the first tab reuses its live page.
"""

import argparse
from collections import Counter
import ctypes
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
from threading import Lock, Thread
import time

from ram_delta import WindowsMetrics, measure, runner


PATHS = ("/selected", *(f"/inactive-{index}" for index in range(1, 257)))
MEMORY = ("private_ws_bytes", "private_commit_bytes")
TIMEOUT = 5


def page_title(phase, path):
    return f"Lazy memory {phase} {path}"


class Page(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def parse_request(self):
        if not super().parse_request():
            return False
        with self.server.lock:
            self.server.hits[f"{self.command} {self.path}"] += 1
            self.phase = self.server.phase
        return True

    def do_GET(self):
        if self.path not in PATHS:
            self.send_error(404)
            return
        label = page_title(self.phase, self.path)
        # The data URL suppresses a separate favicon request. The restored
        # title differs from the title persisted during the seed launch.
        data = (
            f'<!doctype html><title>{label}</title><link rel="icon" href="data:,">'
            f"<h1>{label}</h1>"
        ).encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def loaded_frame(job, phase):
    frame = runner.wait_for(lambda: job.main_window("Astra"), TIMEOUT)
    if not frame:
        raise RuntimeError(f"The {phase} window did not open")
    expect_page(job, frame, phase, PATHS[0])
    return frame


def expect_page(job, frame, phase, path):
    caption = page_title(phase, path) + " — Astra"
    if not runner.wait_for(lambda: job.owned_title(frame) == caption, TIMEOUT):
        raise RuntimeError(
            f"Expected window title {caption!r}, got {job.owned_title(frame)!r}"
        )


def live_tab_count(job, frame):
    api = job.api

    def manager():
        found = []

        @api.callback
        def visit(hwnd, _):
            if api.pid(hwnd) == job.process.pid and api.visible(hwnd):
                if api.title(hwnd) == "Browser Task Manager":
                    found.append(hwnd)
            return True

        api.enum_windows(visit, 0)
        return found[0] if found else None

    job.key(frame, 0x1B, (0x10,))  # Shift+Escape
    dialog = runner.wait_for(manager, TIMEOUT)
    if not dialog:
        raise RuntimeError("Browser Task Manager did not open")
    try:
        tabs = api.find_child(dialog, None, "SysListView32", None)
        while tabs and api.control_id(tabs) != 108:
            tabs = api.find_child(dialog, tabs, "SysListView32", None)
        count = ctypes.c_size_t()
        # LVM_GETITEMCOUNT returns a scalar and requires no cross-process buffer.
        if (
            not tabs
            or api.pid(tabs) != job.process.pid
            or not api.send(tabs, 0x1004, 0, 0, 0x23, 750, ctypes.byref(count))
        ):
            raise RuntimeError("Could not read the live Task Manager tab count")
        return count.value
    finally:
        job.post_owned(dialog, 0x10)  # WM_CLOSE
        if not runner.wait_for(lambda: not manager(), TIMEOUT):
            raise RuntimeError("Browser Task Manager did not close")


def run(api, metrics, browser, profile, server, report):
    urls = tuple(f"http://127.0.0.1:{server.server_port}{path}" for path in PATHS)
    argv, env = runner.browser_command(browser, profile, urls, "fresh")
    # Seed through Astra's normal save path without loading the 256 inactive pages.
    argv.insert(1, "--lazy")
    with runner.Job(api, argv, env) as job:
        loaded_frame(job, "seed")
        if not job.graceful_exit("Astra", TIMEOUT):
            raise RuntimeError("The seed job did not close cleanly")
    seed = runner.astra_session(profile, TIMEOUT)
    if seed.dirty or seed.urls != urls or seed.active_url != urls[0]:
        raise RuntimeError(
            "Astra did not save all ordered seed tabs and the selected page"
        )

    with server.lock:
        server.phase = "restore"
        server.hits.clear()
    argv, env = runner.browser_command(browser, profile, (), "restore")
    startup_requests = {f"GET {PATHS[0]}": 1}
    selection_requests = {**startup_requests, f"GET {PATHS[-1]}": 1}
    try:
        with runner.Job(api, argv, env) as job:
            frame = loaded_frame(job, "restore")
            report["selected_page_seconds"] = round(
                time.perf_counter() - job.started, 3
            )
            startup = runner.astra_session(profile, TIMEOUT)
            if not startup.dirty or startup.layout != seed.layout:
                raise RuntimeError(
                    "Astra did not restore the saved tab order and selection"
                )

            # Sample before opening Task Manager so its UI is outside the measurement.
            report["startup_memory"] = measure(job, metrics, (0.55, 0.80, 1.05))
            for sample in report["startup_memory"]["samples"]:
                if any(sample[key] <= 0 for key in MEMORY):
                    raise RuntimeError("A startup memory sample was not positive")

            report["restored_tab_count"] = live_tab_count(job, frame)
            if report["restored_tab_count"] != len(urls):
                raise RuntimeError(
                    f"Expected {len(urls)} tabs, got {report['restored_tab_count']}"
                )

            with server.lock:
                report["restore_requests"] = dict(server.hits)
                report["restore_request_count"] = sum(server.hits.values())
                server.phase = "activate"
            if report["restore_requests"] != startup_requests:
                raise RuntimeError(
                    f"Expected one selected-page request, got {report['restore_requests']}"
                )

            job.key(frame, 0x39, (0x11,))  # Ctrl+9 selects the last tab.
            expect_page(job, frame, "activate", PATHS[-1])
            job.key(frame, 0x31, (0x11,))  # Ctrl+1 returns to the live first tab.
            expect_page(job, frame, "restore", PATHS[0])
            if not job.graceful_exit("Astra", TIMEOUT):
                raise RuntimeError("The restored job did not close cleanly")
    finally:
        with server.lock:
            report["requests_through_exit"] = dict(server.hits)
    if report["requests_through_exit"] != selection_requests:
        raise RuntimeError(
            f"Expected one request per selected page, got {report['requests_through_exit']}"
        )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=Path("out/lazy-memory"))
    args = parser.parse_args()
    exe = args.exe.resolve(strict=True)
    args.out.mkdir(parents=True, exist_ok=True)
    report = {"status": "failed", "exe": str(exe), "expected_tab_count": len(PATHS)}
    try:
        browser = runner.Browser("Astra", exe, runner.browser_version(exe))
        with exe.open("rb") as stream:
            report.update(version=browser.version, sha256=runner.hashlib_file(stream))
        runner.verify_profile_policy(browser)
        api = runner.Windows()
        profile = runner.disposable_profile()
        try:
            with (
                WindowsMetrics() as metrics,
                ThreadingHTTPServer(("127.0.0.1", 0), Page) as server,
            ):
                server.lock = Lock()
                server.hits = Counter()
                server.phase = "seed"
                worker = Thread(target=server.serve_forever, args=(0.05,), daemon=True)
                worker.start()
                try:
                    run(api, metrics, browser, profile, server, report)
                finally:
                    server.shutdown()
                    worker.join()
        finally:
            report["profile_removed"] = runner.remove_profile(profile)
        if not report["profile_removed"]:
            raise RuntimeError(f"Could not remove the disposable profile {profile}")
        report["status"] = "passed"
    except Exception as error:
        report["error"] = str(error)
        raise
    finally:
        (args.out / "results.json").write_text(
            json.dumps(report, indent=2) + "\n", encoding="utf-8"
        )

    memory = report["startup_memory"]["median"]
    print(
        f"Restored {report['restored_tab_count']} tabs with one initial HTTP request, "
        f"{memory['private_ws_bytes'] / 2**20:.1f} MiB private WS and "
        f"{memory['private_commit_bytes'] / 2**20:.1f} MiB private commit"
    )


if __name__ == "__main__":
    main()
