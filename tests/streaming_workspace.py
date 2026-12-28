"""Verify the streaming workspace keeps the selected pane roles on resume and restart."""

import argparse
from collections import Counter
from contextlib import closing
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import sqlite3
from threading import Lock, Thread
import time

from reclaim_guards import runner
from session_layout import CTRL, SessionWindow


COMPANION, PLAYER, DEFAULT = "/companion", "/player", "/default"
PAGES = {
    COMPANION: "Streaming companion fixture",
    PLAYER: "Streaming player fixture",
    DEFAULT: "Default workspace fixture",
}
WORKSPACE = "Streaming"
SHIFT = 0x10
CLOSE_TIMEOUT = 5


class Fixture(ThreadingHTTPServer):
    def __init__(self):
        self.hits = Counter()
        self.loaded = Counter()
        self.lock = Lock()
        super().__init__(("127.0.0.1", 0), Page)

    @property
    def origin(self):
        return f"http://127.0.0.1:{self.server_port}"

    def url(self, path):
        return self.origin + path

    def requests(self):
        with self.lock:
            return dict(self.hits)

    def completions(self):
        with self.lock:
            return dict(self.loaded)


class Page(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def handle(self):
        try:
            super().handle()
        except (BrokenPipeError, ConnectionResetError):
            pass

    def do_GET(self):
        page = self.path.removesuffix("/ready")
        if page not in PAGES:
            self.send_error(404)
            return
        if page != self.path:
            with self.server.lock:
                self.server.loaded[page] += 1
            self.send_response(204)
            self.end_headers()
            return
        with self.server.lock:
            self.server.hits[page] += 1
        title = PAGES[page]
        body = (
            f'<!doctype html><link rel="icon" href="data:,">'
            f"<title>{title}</title><h1>{title}</h1>"
            "<script>addEventListener('load', () => fetch(location.pathname + '/ready'),"
            " {once:true});</script>"
        ).encode("utf-8")
        self.send_response(200)
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def at(window, path):
    title = PAGES[path] + " — Astra"
    url = window.fixture.url(path)
    window.expect(title, lambda: window.job.owned_title(window.frame) == title)
    address = window.job.astra_address(window.frame)
    window.expect(url, lambda: window.text(address) == url)
    window.evidence["actions"].append({"title": title, "url": url})


def open_streaming(window):
    window.job.key(window.frame, ord("M"), (CTRL, SHIFT))


def close_loaded(window, expected_loads):
    fixture = window.fixture
    expected = dict.fromkeys(PAGES, expected_loads)
    window.expect(
        "load completion from all three pages",
        lambda: fixture.completions() == expected,
    )
    window.evidence["completed_loads"] = fixture.completions()
    started = time.perf_counter()
    # Allow each session its full shutdown timeout after the pages finish loading.
    window.deadline = started + CLOSE_TIMEOUT
    try:
        window.close()
    except RuntimeError as error:
        pids = window.job.pids()
        state = {
            "remaining_pids": pids,
            "frame_open": bool(window.job.main_window("Astra")),
        }
        if prompt := window.window("#32770", "Close pages?"):
            edit = window.api.find_child(prompt, None, "Edit", None)
            state["close_prompt"] = window.text(edit) if edit else True
        window.evidence["shutdown_state"] = state
        raise RuntimeError(f"{error}. Shutdown state: {state!r}") from error
    finally:
        window.evidence["shutdown_seconds"] = round(time.perf_counter() - started, 3)
    window.evidence["requests"] = fixture.requests()
    if window.evidence["requests"] != expected:
        raise RuntimeError(
            f"Expected {expected_loads} request(s) per original page, "
            f"found {window.evidence['requests']!r}"
        )


def read_layout(profile):
    database = profile / "profiles" / "Default" / "session.sqlite3"
    with closing(sqlite3.connect(database.as_uri() + "?mode=ro", uri=True)) as db:
        (dirty,) = db.execute("SELECT dirty FROM run_state WHERE id=1").fetchone()
        rows = db.execute(
            "SELECT kind, payload FROM session_rows WHERE kind IN (3, 4) "
            "ORDER BY kind, owner, position"
        ).fetchall()
    (window,) = (json.loads(value) for kind, value in rows if kind == 3)
    tabs = [json.loads(value) for kind, value in rows if kind == 4]
    return {
        "dirty": dirty,
        "window": {
            key: window.get(key)
            for key in ("id", "active", "workspace", "split", "streaming_pair")
        },
        "keep_awake": [tab["keep_awake"] for tab in tabs],
        "tabs": [{key: tab[key] for key in ("id", "url", "workspace")} for tab in tabs],
    }


def check_layout(layout, fixture, *, resumed):
    if layout["dirty"] != 0:
        raise RuntimeError(f"Expected a clean session save: {layout!r}")
    if layout["keep_awake"] != [resumed, resumed, False]:
        raise RuntimeError(f"Unexpected keep-awake protection: {layout['keep_awake']!r}")
    tabs = layout["tabs"]
    expected_tabs = [
        (fixture.url(COMPANION), WORKSPACE),
        (fixture.url(PLAYER), WORKSPACE),
        (fixture.url(DEFAULT), ""),
    ]
    actual_tabs = [(tab["url"], tab["workspace"]) for tab in tabs]
    if actual_tabs != expected_tabs or len({tab["id"] for tab in tabs}) != len(PAGES):
        raise RuntimeError(f"Expected the original tabs in original order: {tabs!r}")
    companion, player, default = [tab["id"] for tab in tabs]
    expected_window = (WORKSPACE, player, companion) if resumed else ("", default, None)
    window = layout["window"]
    actual_window = tuple(window[key] for key in ("workspace", "active", "split"))
    if actual_window != expected_window or window["streaming_pair"] != [
        player,
        companion,
    ]:
        raise RuntimeError(
            f"Expected workspace, active and split {expected_window!r} "
            f"and streaming pair {[player, companion]!r}, observed {window!r}"
        )


def exercise(browser, profile, fixture, evidence):
    api = runner.Windows()
    urls = [fixture.url(path) for path in PAGES]
    argv, env = runner.browser_command(browser, profile, urls, "fresh")
    env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = (
        f"--disable-background-networking --proxy-server={fixture.origin}"
    )
    seed = evidence.setdefault("seed", {})
    with runner.Job(api, argv, env) as job:
        window = SessionWindow(job, fixture, "seed", seed)
        at(window, COMPANION)
        # Wait for the title used in the chooser's existing-tab row.
        job.key(window.frame, ord("2"), (CTRL,))
        at(window, PLAYER)
        open_streaming(window)
        window.choose(
            "Choose a stream for the left pane",
            f"Move here   ·   {PAGES[PLAYER]}   ·   {fixture.origin}",
        )
        window.choose(
            "Choose a page for the right pane",
            f"Move here   ·   {PAGES[COMPANION]}   ·   {fixture.origin}",
        )
        at(window, PLAYER)
        # The companion is first in tab order. Selecting it swaps the live
        # panes, but Resume should return the player to its chosen role.
        job.key(window.frame, ord("1"), (CTRL,))
        at(window, COMPANION)
        open_streaming(window)
        window.choose("Streaming workspace", "Resume the streaming workspace")
        at(window, PLAYER)
        window.switch_workspace("Default")
        at(window, DEFAULT)
        close_loaded(window, 1)
    seed["layout"] = read_layout(profile)
    check_layout(seed["layout"], fixture, resumed=False)

    argv, restore_env = runner.browser_command(browser, profile, (), "restore")
    restore_env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = env[
        "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"
    ]
    restored = evidence.setdefault("restored", {})
    with runner.Job(api, argv, restore_env) as job:
        window = SessionWindow(job, fixture, "restore", restored)
        at(window, DEFAULT)
        # A saved title is available before the lazy controller finishes.
        # Wait for a real document before moving it to the background.
        window.expect("default page restored", lambda: fixture.completions()[DEFAULT] == 2)
        open_streaming(window)
        window.choose("Streaming workspace", "Resume and keep both tabs awake during idle cleanup")
        at(window, PLAYER)
        close_loaded(window, 2)
    restored["layout"] = read_layout(profile)
    check_layout(restored["layout"], fixture, resumed=True)
    if restored["layout"]["tabs"] != seed["layout"]["tabs"]:
        raise RuntimeError("The resumed workspace changed tab identities")


def run(exe, report):
    with exe.open("rb") as stream:
        report.update(exe=str(exe), sha256=runner.hashlib_file(stream))
    browser = runner.Browser("Astra", exe, runner.browser_version(exe))
    report["version"] = browser.version
    runner.verify_profile_policy(browser)
    profile = runner.disposable_profile()
    try:
        with Fixture() as fixture:
            worker = Thread(target=fixture.serve_forever, args=(0.05,), daemon=True)
            worker.start()
            try:
                exercise(browser, profile, fixture, report["evidence"])
            finally:
                fixture.shutdown()
                worker.join()
                report["evidence"]["requests"] = fixture.requests()
                report["evidence"]["completed_loads"] = fixture.completions()
    finally:
        report["profile_removed"] = runner.remove_profile(profile)
    if not report["profile_removed"]:
        raise RuntimeError(f"Could not remove the disposable profile {profile}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=Path("out/streaming-workspace"))
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    started = time.perf_counter()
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
    print(f"Streaming workspace restart and resume passed in {report['seconds']:.2f}s")


if __name__ == "__main__":
    main()
