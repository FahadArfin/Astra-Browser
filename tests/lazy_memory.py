"""Verify startup of hundreds of restored tabs in an isolated Astra job on Windows.

    python -B tests/lazy_memory.py --exe target/release/astra.exe --out out/lazy-memory --tabs 300

Only the selected fixture should make an HTTP request on restore. After
measuring private working set and private commit, check that the last tab loads
on selection and that returning to the first tab reuses its live page.
"""

import argparse
from collections import Counter
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
from threading import Lock, Thread
import time

from quick_sleep import TaskRows
from ram_delta import WindowsMetrics, measure, runner
from reclaim_guards import task_rows
from tab_memory import cells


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
        if self.path not in self.server.paths:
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
    expect_page(job, frame, phase, "/selected")
    return frame


def expect_page(job, frame, phase, path):
    caption = page_title(phase, path) + " — Astra"
    if not runner.wait_for(lambda: job.owned_title(frame) == caption, TIMEOUT):
        raise RuntimeError(
            f"Expected window title {caption!r}, got {job.owned_title(frame)!r}"
        )


    return caption


def startup_activity(job, frame, urls):
    def expect(description, condition):
        result = runner.wait_for(condition, TIMEOUT, 0.02)
        if not result:
            raise RuntimeError(f"Expected {description}")
        return result

    with TaskRows() as reader:
        rows = task_rows(job, frame, reader, expect)
    activities = [(tab["Address"], tab["Activity"]) for tab in map(cells, rows)]
    expected = [(url, "Foreground" if index == 0 else "Unloaded")
                for index, url in enumerate(urls)]
    if activities != expected:
        raise RuntimeError(
            f"Unexpected live Task Manager inventory: {len(activities)} rows, "
            f"{dict(Counter(activity for _, activity in activities))}"
        )
    return dict(Counter(activity for _, activity in activities))


def launch(browser, profile, urls, mode, server):
    argv, env = runner.browser_command(browser, profile, urls, mode)
    argv.insert(3, "--no-address-menu-clipboard")
    env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = (
        f"--disable-background-networking --proxy-server=http://127.0.0.1:{server.server_port}"
        " --proxy-bypass-list=127.0.0.1"
    )
    return argv, env


def run(api, metrics, browser, profile, server, report):
    paths = server.paths
    urls = tuple(f"http://127.0.0.1:{server.server_port}{path}" for path in paths)
    argv, env = launch(browser, profile, urls, "fresh", server)
    # Seed through Astra's normal save path with one WebView2 page.
    argv.insert(3, "--lazy")
    desktop = os.environ.get("ASTRA_DIAGNOSTIC_DESKTOP")
    with runner.Job(api, argv, env, desktop=desktop) as job:
        loaded_frame(job, "seed")
        if not job.graceful_exit("Astra", TIMEOUT):
            raise RuntimeError("The seed job did not close cleanly")
    seed = runner.astra_session(profile, TIMEOUT)
    report["seed"] = {
        "clean": not seed.dirty,
        "tab_count": len(seed.tabs),
        "ordered_urls_match": seed.urls == urls,
        "selected_first": seed.active_url == urls[0],
    }
    if seed.dirty or seed.urls != urls or seed.active_url != urls[0]:
        raise RuntimeError(
            "Astra did not save all ordered seed tabs and the selected page"
        )

    startup_requests = {f"GET {paths[0]}": 1}
    selection_requests = {**startup_requests, f"GET {paths[-1]}": 1}
    with server.lock:
        report["seed"]["requests"] = dict(server.hits)
        if report["seed"]["requests"] != startup_requests:
            raise RuntimeError("The seed launched more than the selected page")
        server.phase = "restore"
        server.hits.clear()
    argv, env = launch(browser, profile, (), "restore", server)
    try:
        with runner.Job(api, argv, env, desktop=desktop) as job:
            frame = loaded_frame(job, "restore")
            report["selected_page_seconds"] = round(
                time.perf_counter() - job.started, 3
            )
            startup = runner.astra_session(profile, TIMEOUT)
            report["restored_saved_layout"] = startup.layout == seed.layout
            report["restored_selected_title"] = job.owned_title(frame)
            if not startup.dirty or not report["restored_saved_layout"]:
                raise RuntimeError(
                    "Astra did not restore the saved tab order and selection"
                )

            # Sample before opening Task Manager so its UI is outside the measurement.
            report["startup_memory"] = measure(job, metrics, (0.55, 0.80, 1.05))
            for sample in report["startup_memory"]["samples"]:
                if any(sample[key] <= 0 for key in MEMORY):
                    raise RuntimeError("A startup memory sample was not positive")

            report["startup_tab_activity"] = startup_activity(job, frame, urls)
            report["restored_tab_count"] = sum(report["startup_tab_activity"].values())

            with server.lock:
                report["restore_requests"] = dict(server.hits)
                report["restore_request_count"] = sum(server.hits.values())
                server.phase = "activate"
            if report["restore_requests"] != startup_requests:
                raise RuntimeError(
                    f"Expected one selected-page request, got {report['restore_requests']}"
                )

            job.key(frame, 0x39, (0x11,))  # Ctrl+9 selects the last tab.
            report["last_tab_title"] = expect_page(job, frame, "activate", paths[-1])
            job.key(frame, 0x31, (0x11,))  # Ctrl+1 returns to the live first tab.
            report["return_title"] = expect_page(job, frame, "restore", paths[0])
            if not job.graceful_exit("Astra", TIMEOUT):
                raise RuntimeError("The restored job did not close cleanly")
    finally:
        with server.lock:
            report["requests_through_exit"] = dict(server.hits)
    final = runner.astra_session(profile, TIMEOUT)
    report["saved_layout_after_restore"] = not final.dirty and final.layout == seed.layout
    if not report["saved_layout_after_restore"]:
        raise RuntimeError("The restored session did not close and save its original layout")
    if report["requests_through_exit"] != selection_requests:
        raise RuntimeError(
            f"Expected one request per selected page, got {report['requests_through_exit']}"
        )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=Path("out/lazy-memory"))
    parser.add_argument("--tabs", type=int, default=257)
    args = parser.parse_args()
    if not 2 <= args.tabs <= 500:
        parser.error("--tabs must be between 2 and 500")
    paths = ("/selected", *(f"/{index}" for index in range(1, args.tabs)))
    exe = args.exe.resolve(strict=True)
    args.out.mkdir(parents=True, exist_ok=True)
    report = {"status": "failed", "exe": str(exe), "expected_tab_count": len(paths)}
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
                server.paths = paths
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
