"""Read the native Task Manager during a discarded article's restoration."""

import argparse
from collections import Counter
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
from threading import Event, Lock, Thread
import time

from quick_sleep import TaskRows
from reclaim_guards import runner, task_rows
from tab_memory import cells


FRONT = "/front"
ARTICLE = "/article"
RESTORED_IMAGE = "/restored-image.svg"
CTRL, SHIFT = 0x11, 0x10
INITIAL_HITS = {FRONT: 1, ARTICLE: 1}


def title(path, visit):
    return f"Restore state {path} visit {visit}"


class Fixture(BaseHTTPRequestHandler):
    def handle(self):
        try:
            super().handle()
        except ConnectionResetError:
            # WebView2 can cancel a speculative connection or a pending response.
            pass

    def log_message(self, *_):
        pass

    def do_GET(self):
        if self.path not in (FRONT, ARTICLE, RESTORED_IMAGE):
            self.send_error(404)
            return
        with self.server.lock:
            self.server.hits[self.path] += 1
            visit = self.server.hits[self.path]

        content_type = "text/html; charset=utf-8"
        label = title(self.path, visit)
        body = f"<!doctype html><title>{label}</title><article><h1>{label}</h1>"
        if self.path == ARTICLE and visit == 2:
            # Only the replacement document references this image.
            body += f'<img src="{RESTORED_IMAGE}" alt="Restored article illustration">'
            if not self.server.release_response.wait(8):
                self.send_error(504)
                return
        if self.path == RESTORED_IMAGE:
            content_type = "image/svg+xml"
            body = '<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"/>'
        else:
            body += "</article>"
        data = body.encode("utf-8")
        self.send_response(200)
        self.send_header("Content-Type", content_type)
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def check(job, server, reader, evidence):
    deadline = job.started + 7
    base = f"http://127.0.0.1:{server.server_port}"

    def hits():
        with server.lock:
            return dict(server.hits)

    def expect(description, condition):
        result = runner.wait_for(condition, deadline - time.perf_counter(), 0.025)
        if not result:
            raise RuntimeError(f"Expected {description}. Fixture requests: {hits()}")
        return result

    frame = expect("the owned Astra frame", lambda: job.main_window("Astra"))

    def page(path, visit=1):
        return job.owned_title(frame) == title(path, visit) + " \u2014 Astra"

    def sample(phase):
        rows = task_rows(job, frame, reader, expect)
        evidence[phase] = {"rows": rows, "requests": hits()}
        columns = [cells(row) for row in rows]
        tabs = {tab["Address"]: tab["Activity"] for tab in columns}
        if len(rows) != 2 or tabs.keys() != {base + FRONT, base + ARTICLE}:
            raise RuntimeError(f"Unexpected Task Manager tabs at {phase}: {rows!r}")
        return tabs[base + FRONT], tabs[base + ARTICLE]

    def expect_activities(phase, front, article):
        expect(
            f"{front} and {article} at {phase}",
            lambda: sample(phase) == (front, article),
        )

    expect("the initial foreground page", lambda: page(FRONT))
    job.key(frame, ord("2"), (CTRL,))
    expect("the article's initial document", lambda: page(ARTICLE))
    job.key(frame, ord("1"), (CTRL,))
    expect("the foreground page after hiding the article", lambda: page(FRONT))
    expect_activities("before_reclaim", "Foreground", "Background")
    if hits() != INITIAL_HITS:
        raise RuntimeError("The initial fixture documents must each load exactly once")

    job.key(frame, 0x77, (CTRL, SHIFT))  # Ctrl+Shift+F8
    expect_activities("discarded", "Foreground", "Unloaded")
    if hits() != INITIAL_HITS:
        raise RuntimeError("The article navigated before reselection")

    # Queue Shift+Escape immediately. Restoring ends when the controller is
    # attached, before the HTTP request whose response the fixture holds back.
    job.key(frame, ord("2"), (CTRL,))
    _, activity = sample("reselected")
    response_held = {**INITIAL_HITS, ARTICLE: 2}
    expect(
        "the replacement request with its response held",
        lambda: hits() == response_held,
    )
    expect_activities("response_held", "Background", "Foreground \u00b7 Loading")
    server.release_response.set()

    final_hits = {**response_held, RESTORED_IMAGE: 1}
    expect(
        "the replacement title and the parsed article image request",
        lambda: page(ARTICLE, 2) and hits() == final_hits,
    )
    expect_activities("restored", "Background", "Foreground")
    evidence["restored_title"] = job.owned_title(frame)
    if hits() != final_hits:
        raise RuntimeError(f"Unexpected navigation during restoration: {hits()}")
    if activity != "Restoring \u00b7 Loading":
        raise RuntimeError(
            f"The immediate Task Manager snapshot showed {activity!r} instead of Restoring"
        )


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
            server.release_response = Event()
            urls = [
                f"http://127.0.0.1:{server.server_port}{path}"
                for path in (FRONT, ARTICLE)
            ]
            argv, env = runner.browser_command(browser, profile, urls, "fresh")
            thread = Thread(target=server.serve_forever, args=(0.05,), daemon=True)
            thread.start()
            try:
                with (
                    TaskRows() as reader,
                    runner.Job(runner.Windows(), argv, env) as job,
                ):
                    check(job, server, reader, report["evidence"])
            finally:
                server.release_response.set()
                server.shutdown()
                thread.join()
    finally:
        report["profile_removed"] = runner.remove_profile(profile)
    if not report["profile_removed"]:
        raise RuntimeError(f"Could not remove the disposable profile {profile}")


def main():
    started = time.perf_counter()
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=Path("out/restore-state"))
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    report = {"status": "failed", "evidence": {}}
    try:
        run(args.exe.resolve(strict=True), report)
        report["status"] = "passed"
    except Exception as error:
        report["error"] = str(error)
        raise
    finally:
        report["seconds"] = round(time.perf_counter() - started, 3)
        (args.out / "results.json").write_text(
            json.dumps(report, indent=2) + "\n", encoding="utf-8"
        )
    print(f"Discarded article restoration passed in {report['seconds']:.2f}s")


if __name__ == "__main__":
    main()
