"""Verify Astra saves and restores the visible tab's top-level vertical scroll."""

import argparse
from contextlib import closing
import ctypes
from ctypes import wintypes
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import secrets
import sqlite3
from threading import Lock, Thread
import time

from isolated_desktop import run_on_desktop
from ram_delta import runner


SEED_Y = 1736
TIMEOUT = 8
PAGE = """<!doctype html><meta charset="utf-8">
<title>Astra scroll restore {phase}</title><link rel="icon" href="data:,">
<style>html {{overflow-anchor:none}} body {{margin:0;min-height:7500px}} h1 {{margin:0}}</style>
<h1>Astra scroll fixture</h1>
<script>
history.scrollRestoration = 'manual';
function report(event) {{
    navigator.sendBeacon({beacon}, JSON.stringify({{
        phase: {phase_js}, event, y: Math.round(scrollY),
        navigation: performance.getEntriesByType('navigation')[0].type,
        history_mode: history.scrollRestoration,
        top_level: window === window.top,
    }}));
}}
report('initial');
addEventListener('scroll', () => report('scroll'), {{passive: true}});
addEventListener('load', () => report('load'), {{once: true}});
{seed_script}
</script>"""


class Fixture(ThreadingHTTPServer):
    def __init__(self):
        super().__init__(("127.0.0.1", 0), Page)
        self.origin = f"http://127.0.0.1:{self.server_port}"
        self.article = "/article-" + secrets.token_hex(8)
        self.beacon = self.article + "/position"
        self.url = self.origin + self.article
        self.lock = Lock()
        self.phase = "seed"
        self.documents = []
        self.events = []

    def snapshot(self):
        with self.lock:
            return {"documents": list(self.documents), "beacons": list(self.events)}


class Page(BaseHTTPRequestHandler):
    def handle(self):
        try:
            super().handle()
        except (BrokenPipeError, ConnectionResetError):
            # WebView2 may close a connection as the owned window exits.
            pass

    def log_message(self, *_):
        pass

    def do_GET(self):
        if self.path != self.server.article:
            self.send_error(404)
            return
        with self.server.lock:
            phase = self.server.phase
            self.server.documents.append(phase)
        # The fresh document on restart can only observe scroll. Only the seed
        # document moves itself, to supply reproducible input before WM_CLOSE.
        seed_script = ""
        if phase == "seed":
            seed_script = (
                "addEventListener('load', () => setTimeout(() => "
                f"scrollTo(0, {SEED_Y}), 0), {{once: true}});"
            )
        elif self.server.reflow:
            # Only the browser may move the viewport. Simulate a lazy feed
            # replacing placeholders after first reaching its saved offset.
            seed_script = """
                document.body.style.minHeight = "0px";
                addEventListener("load", () => setTimeout(() => {
                    document.body.style.minHeight = "7500px";
                }, 450));
                function collapse() {
                    if (Math.abs(scrollY - SEED_OFFSET) > 1) return;
                    removeEventListener("scroll", collapse);
                    setTimeout(() => document.body.style.minHeight = "0px", 60);
                    setTimeout(() => document.body.style.minHeight = "7500px", 210);
                }
                addEventListener("scroll", collapse);
            """.replace("SEED_OFFSET", str(SEED_Y))
        body = PAGE.format(
            phase=phase,
            phase_js=json.dumps(phase),
            beacon=json.dumps(self.server.beacon),
            seed_script=seed_script,
        ).encode("utf-8")
        self.send_response(200)
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        if (
            self.path != self.server.beacon
            or self.headers.get("Origin") != self.server.origin
        ):
            self.send_error(404)
            return
        length = self.headers.get("Content-Length", "")
        if not length.isdecimal() or not 0 < int(length) <= 512:
            self.send_error(400)
            return
        try:
            event = json.loads(self.rfile.read(int(length)))
        except ValueError:
            self.send_error(400)
            return
        if (
            not isinstance(event, dict)
            or event.get("phase") not in ("seed", "restore")
            or event.get("event") not in ("initial", "load", "scroll")
            or type(event.get("y")) is not int
        ):
            self.send_error(400)
            return
        with self.server.lock:
            self.server.events.append(event)
        self.send_response(204)
        self.end_headers()


def saved_position(profile, url):
    database = profile / "profiles" / "Default" / "session.sqlite3"
    with closing(sqlite3.connect(database.as_uri() + "?mode=ro", uri=True)) as conn:
        dirty = conn.execute("SELECT dirty FROM run_state WHERE id = 1").fetchone()
        rows = conn.execute(
            "SELECT kind, owner, position, payload FROM session_rows "
            "WHERE kind IN (3, 4) ORDER BY kind, owner, position"
        ).fetchall()
    if dirty != (0,) or [(kind, owner, row) for kind, owner, row, _ in rows] != [
        (3, 0, 0),
        (4, 0, 0),
    ]:
        raise RuntimeError(
            f"Expected a clean session with one active tab, found {dirty!r}, {rows!r}"
        )
    window, tab = [json.loads(row[3]) for row in rows]
    if (
        tab["url"] != url
        or window["active"] != tab["id"]
        or type(tab["scroll"]) is not int
    ):
        raise RuntimeError(f"Expected the active fixture tab's saved scroll: {tab!r}")
    return {
        "dirty": dirty[0],
        "id": tab["id"],
        "url": tab["url"],
        "scroll": tab["scroll"],
    }


def observe(job, fixture, phase, expected_y, evidence):
    deadline = job.started + TIMEOUT
    evidence["pid"] = job.process.pid
    title = f"Astra scroll restore {phase} \u2014 Astra"

    def frame_ready():
        frame = job.main_window("Astra")
        if (
            frame
            and job.api.pid(frame) == job.process.pid
            and job.owned_title(frame) == title
        ):
            return frame
        return None

    def expect(description, condition):
        result = runner.wait_for(condition, deadline - time.perf_counter(), 0.02)
        if result is None:
            raise RuntimeError(
                f"Expected {description} during {phase}: {fixture.snapshot()!r}"
            )
        return result

    expect("the owned Astra frame with the new document title", frame_ready)

    def sample(stage, y=None):
        for event in fixture.snapshot()["beacons"]:
            if (
                event["phase"] == phase
                and event["event"] == stage
                and event.get("history_mode") == "manual"
                and event.get("navigation") == "navigate"
                and event.get("top_level") is True
                and (y is None or abs(event["y"] - y) <= 1)
            ):
                return event
        return None

    evidence["initial"] = expect(
        "a fresh document starting at the top", lambda: sample("initial", 0)
    )
    evidence["load"] = expect("the top-level document load", lambda: sample("load"))
    evidence["position"] = expect(
        f"a top-level scroll to {expected_y} CSS pixels",
        lambda: sample("scroll", expected_y),
    )
    if fixture.reflow and phase == "restore":

        def recovered():
            moves = [
                e["y"]
                for e in fixture.snapshot()["beacons"]
                if e["phase"] == phase and e["event"] == "scroll"
            ]
            if len(moves) >= 3 and moves[-3:] == [expected_y, 0, expected_y]:
                return moves
            return None

        evidence["scroll_after_reflow"] = expect(
            "the restored offset after a feed collapse and regrowth", recovered
        )
    if not job.graceful_exit("Astra", max(0, deadline - time.perf_counter())):
        raise RuntimeError(f"Astra did not exit after closing the {phase} window")
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    get_exit_code = runner.define(
        kernel, "GetExitCodeProcess", [wintypes.HANDLE, ctypes.POINTER(wintypes.DWORD)]
    )
    exit_code = wintypes.DWORD()
    if not get_exit_code(job.process.process, ctypes.byref(exit_code)):
        raise ctypes.WinError(ctypes.get_last_error())
    evidence["exit_code"] = exit_code.value
    if exit_code.value:
        raise RuntimeError(f"Astra exited with status {exit_code.value} during {phase}")
    return evidence["position"]["y"]


def exercise(browser, profile, fixture, evidence, desktop):
    api = runner.Windows()

    def launch(phase, urls, mode, expected_y):
        argv, env = runner.browser_command(browser, profile, urls, mode)
        env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = (
            f"--disable-background-networking --proxy-server={fixture.origin}"
        )
        with runner.Job(api, argv, env, desktop=desktop) as job:
            return observe(
                job, fixture, phase, expected_y, evidence.setdefault(phase, {})
            )

    initial_y = launch("seed", [fixture.url], "fresh", SEED_Y)
    committed = saved_position(profile, fixture.url)
    evidence["committed_session"] = committed
    if abs(committed["scroll"] - initial_y) > 1:
        raise RuntimeError(
            f"Astra saved Y={committed['scroll']} after observing Y={initial_y}"
        )

    # Retain Astra's native profile and SQLite session. Start WebView2 with no
    # cache, cookies or Chromium history from the seed process.
    runtime = profile / "profiles" / "Default" / "WebView2"
    if runtime.resolve(strict=True) != runtime or not runtime.is_dir():
        raise RuntimeError(
            "The disposable WebView2 folder did not pass its ownership check"
        )
    runtime.rename(runtime.with_name("WebView2-seed"))
    # Astra requires the owned engine directory even before the first launch.
    runtime.mkdir()
    evidence["fresh_runtime_on_restart"] = True
    with fixture.lock:
        fixture.phase = "restore"

    restored_y = launch("restore", [], "restore", committed["scroll"])
    final = saved_position(profile, fixture.url)
    evidence["restored_session"] = final
    if final["id"] != committed["id"] or abs(final["scroll"] - restored_y) > 1:
        raise RuntimeError(
            f"The restored session did not retain the visible tab and scroll: {final!r}"
        )
    if fixture.snapshot()["documents"] != ["seed", "restore"]:
        raise RuntimeError("Expected one fresh fixture document on each launch")


def run(exe, report, desktop=None, reflow=False):
    with exe.open("rb") as stream:
        report.update(exe=str(exe), sha256=runner.hashlib_file(stream))
    browser = runner.Browser("Astra", exe, runner.browser_version(exe))
    runner.verify_profile_policy(browser)
    profile = runner.disposable_profile()
    try:
        with Fixture() as fixture:
            fixture.reflow = reflow
            worker = Thread(target=fixture.serve_forever, args=(0.05,), daemon=True)
            worker.start()
            try:
                exercise(browser, profile, fixture, report["evidence"], desktop)
            finally:
                fixture.shutdown()
                worker.join()
                report["evidence"]["fixture"] = fixture.snapshot()
    finally:
        report["profile_removed"] = runner.remove_profile(profile)
    if not report["profile_removed"]:
        raise RuntimeError(f"Could not remove the disposable profile {profile}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=Path("out/scroll-restore"))
    parser.add_argument(
        "--reflow", action="store_true", help="collapse and regrow the restored feed"
    )
    parser.add_argument("--isolated-desktop", action="store_true")
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    started = time.perf_counter()
    report = {"status": "failed", "evidence": {}}
    try:
        exe = args.exe.resolve(strict=True)
        if args.isolated_desktop:
            run_on_desktop(lambda desktop: run(exe, report, desktop, args.reflow))
        else:
            run(exe, report, reflow=args.reflow)
        report["status"] = "passed"
    except Exception as error:
        report["error"] = str(error)
        raise
    finally:
        report["seconds"] = round(time.perf_counter() - started, 3)
        (args.out / "results.json").write_text(
            json.dumps(report, indent=2) + "\n", encoding="utf-8"
        )
    print(f"Scroll restoration passed in {report['seconds']:.2f}s")


if __name__ == "__main__":
    main()
