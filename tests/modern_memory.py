"""Verify a live web app gets a low-memory target without suspension.

python -B tests/modern_memory.py --exe target/release/astra.exe --out out/modern-memory
"""

import argparse
from collections import Counter
from http.server import ThreadingHTTPServer
import json
from pathlib import Path
from threading import Lock, Thread
import time

from reclaim_guards import (
    DRAFT,
    DYNAMIC,
    FOREGROUND,
    MEDIA,
    MEDIA_HTML,
    SIGNAL,
    Fixture,
    TaskRows,
    advanced,
    caption,
    cells,
    runner,
    snapshot,
    task_rows,
)


PAGES = (FOREGROUND, DYNAMIC, DRAFT, MEDIA)
BACKGROUND = PAGES[1:]
ROWS = 6000
FEED = "<main>" + "<div>Feed entry</div>" * ROWS + "</main>"
WEB_APP = """<form><input type="search" aria-label="Search feed"></form>
<video preload="none" aria-label="Video preview"></video>
{feed}
<script>
const search = document.querySelector('input[type="search"]');
const video = document.querySelector('video');
const draft = {draft};
if (draft) {{
    search.value = draft;
    search.dispatchEvent(new Event('input', {{bubbles: true}}));
}}
function state() {{
    return search.value === draft && search.defaultValue === ''
        && document.querySelector('main').children.length === {rows}
        && video.paused && !video.srcObject && !video.currentSrc && !video.hasAttribute('src');
}}
"""


class ModernFixture(Fixture):
    def do_GET(self):
        if self.path not in PAGES:
            self.send_error(404)
            return
        with self.server.lock:
            self.server.hits[self.path] += 1
            visit = self.server.hits[self.path]
        title = caption(self.path, visit)
        body = f"<!doctype html><title>{title}</title><h1>{title}</h1>"
        if self.path in (DYNAMIC, DRAFT):
            draft = "Unsaved search query" if self.path == DRAFT else ""
            body += WEB_APP.format(feed=FEED, draft=json.dumps(draft), rows=ROWS)
        elif self.path == MEDIA:
            body += MEDIA_HTML
        if self.path in BACKGROUND:
            body += SIGNAL.replace("VISIT", str(visit))
        self.respond(body.encode())


def check(job, server, reader, report, sweep):
    deadline = job.started + 6.5
    expected_requests = dict.fromkeys(PAGES, 1)

    def expect(description, condition):
        result = runner.wait_for(condition, deadline - time.perf_counter(), 0.025)
        if not result:
            raise RuntimeError(
                f"Expected {description}. Fixture state: {snapshot(server)}"
            )
        return result

    frame = expect("an owned Astra frame", lambda: job.main_window("Astra"))

    def on_page(path):
        return job.owned_title(frame) == caption(path, 1) + " \u2014 Astra"

    titles = {caption(path, 1): path for path in PAGES}
    observations = report["task_manager"] = {}

    def inspect(phase, quiet_activity):
        rows = task_rows(job, frame, reader, expect)
        observations[phase] = rows
        if len(rows) != len(titles) or {row["name"] for row in rows} != titles.keys():
            raise RuntimeError(f"Unexpected Task Manager rows at {phase}: {rows!r}")
        actual = {}
        for row in rows:
            path = titles[row["name"]]
            tab = cells(row)
            if tab.get("Address") != f"http://127.0.0.1:{server.server_port}{path}":
                raise RuntimeError(
                    f"Unexpected Task Manager address at {phase}: {row!r}"
                )
            actual[path] = tab.get("Activity")
        expected = dict.fromkeys(BACKGROUND, "Background")
        expected.update({FOREGROUND: "Foreground", DYNAMIC: quiet_activity})
        if actual != expected:
            raise RuntimeError(
                f"Expected activity {expected!r} at {phase}, got {actual!r}"
            )

    def progress(previous, since=0):
        data = snapshot(server)
        if data["requests"] != expected_requests or not on_page(FOREGROUND):
            return None
        if all(
            advanced(
                path,
                data["hidden"].get(path),
                previous.get(path, {"tick": 0, "state": 0}),
                since,
            )
            for path in BACKGROUND
        ):
            return data
        return None

    expect("the initial foreground fixture", lambda: on_page(FOREGROUND))
    for path in (*BACKGROUND, FOREGROUND):
        job.key(frame, ord("1") + PAGES.index(path), (0x11,))  # Ctrl+number
        expect(caption(path, 1), lambda: on_page(path))

    expect("all three background fixtures running", lambda: progress({}))
    inspect("before", "Background")
    before = report["before"] = snapshot(server)
    job.key(frame, 0x77, (0x11, 0x10))  # Ctrl+Shift+F8
    posted = time.perf_counter() - server.started
    report["shortcut_posted_seconds"] = round(posted, 4)
    after = report["after_shortcut"] = expect(
        "hidden heartbeats and muted playback to advance after reclaim",
        lambda: progress(before["hidden"], posted + 0.45),
    )
    inspect("after_reclaim", "Low memory")
    if sweep:
        # Cross one native 15-second lifecycle sweep before checking again.
        deadline = job.started + 23
        wait_until = server.started + posted + 16
        time.sleep(max(0.0, wait_until - time.perf_counter()))
        report["seconds_since_cleanup"] = round(
            time.perf_counter() - server.started - posted, 3
        )
        inspect("after_timer", "Low memory")
    verified = time.perf_counter() - server.started
    report["final"] = expect(
        "the same hidden documents to keep running after the Task Manager check",
        lambda: progress(after["hidden"], verified),
    )


def run(exe, report, sweep=False):
    with exe.open("rb") as stream:
        report.update(exe=str(exe), sha256=runner.hashlib_file(stream))
    browser = runner.Browser("Astra", exe, runner.browser_version(exe))
    runner.verify_profile_policy(browser)
    profile = runner.disposable_profile()
    try:
        with ThreadingHTTPServer(("127.0.0.1", 0), ModernFixture) as server:
            server.lock = Lock()
            server.hits = Counter()
            server.signals = {"visible": {}, "hidden": {}}
            server.started = time.perf_counter()
            urls = [f"http://127.0.0.1:{server.server_port}{page}" for page in PAGES]
            argv, env = runner.browser_command(browser, profile, urls, "fresh")
            thread = Thread(target=server.serve_forever, args=(0.05,), daemon=True)
            thread.start()
            try:
                with (
                    TaskRows() as reader,
                    runner.Job(runner.Windows(), argv, env) as job,
                ):
                    check(job, server, reader, report, sweep)
            finally:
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
    parser.add_argument("--out", type=Path, default=Path("out/modern-memory"))
    parser.add_argument(
        "--sweep", action="store_true", help="cross one 15-second maintenance interval"
    )
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    report = {"status": "failed", "action": "Ctrl+Shift+F8", "feed_rows": ROWS}
    try:
        run(args.exe.resolve(strict=True), report, args.sweep)
        report["status"] = "passed"
    except Exception as error:
        report["error"] = str(error)
        raise
    finally:
        report["seconds"] = round(time.perf_counter() - started, 3)
        (args.out / "results.json").write_text(
            json.dumps(report, indent=2) + "\n", encoding="utf-8"
        )
    print(f"Modern web app memory check passed in {report['seconds']:.2f}s")


if __name__ == "__main__":
    main()
