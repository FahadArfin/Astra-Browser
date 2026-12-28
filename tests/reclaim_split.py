"""Verify tab visibility and keep-awake guards for Astra's manual memory reclaim.

python -B tests/reclaim_split.py --exe target/release/astra.exe --out out/reclaim-split
"""

import argparse
from collections import Counter
from contextlib import closing
import ctypes
from ctypes import wintypes
from http.server import ThreadingHTTPServer
import json
from pathlib import Path
import sqlite3
from threading import Lock, Thread
import time

from multitask import split_bounds
from ram_delta import Article, PAGES as ARTICLES, runner, title
from tabflows import mouse_coordinates, tab_slots


SELECTED, PANE, KEPT, CONTROL = PAGES = tuple(ARTICLES[:4])
CTRL, SHIFT = 0x11, 0x10


def tab_menu(job, frame, path, keys, expect):
    user = ctypes.WinDLL("user32", use_last_error=True)
    hwnd, rect, point = wintypes.HWND, wintypes.RECT, wintypes.POINT
    get_rect = runner.define(user, "GetClientRect", [hwnd, ctypes.POINTER(rect)])
    get_dpi = runner.define(user, "GetDpiForWindow", [hwnd], wintypes.UINT)
    to_screen = runner.define(user, "ClientToScreen", [hwnd, ctypes.POINTER(point)])
    bounds = rect()
    dpi = get_dpi(frame)
    if not dpi or not get_rect(frame, ctypes.byref(bounds)):
        raise ctypes.WinError(ctypes.get_last_error())
    slots = tab_slots(bounds.right - bounds.left, dpi, len(PAGES))
    left, width, y = slots[PAGES.index(path)]
    screen = point(left + width // 2, y)
    if not to_screen(frame, ctypes.byref(screen)):
        raise ctypes.WinError(ctypes.get_last_error())
    if not job.post_owned(
        frame, 0x007B, frame, mouse_coordinates((screen.x, screen.y))
    ):
        raise RuntimeError("Could not open the owned tab context menu")

    def popups():
        matches = set()

        @job.api.callback
        def visit(window, _):
            if (
                job.api.pid(window) == job.process.pid
                and job.api.visible(window)
                and job.api.class_name(window) == "#32768"
            ):
                matches.add(window)
            return True

        if not job.api.enum_windows(visit, 0):
            raise ctypes.WinError(ctypes.get_last_error())
        return matches

    seen = set()
    for key in keys:
        matching = expect(
            f"owned native menu for mnemonic {key!r}", lambda: popups() - seen
        )
        if len(matching) != 1:
            raise RuntimeError(
                f"More than one owned popup appeared for mnemonic {key!r}"
            )
        menu = matching.pop()
        seen.add(menu)
        if not job.post_owned(menu, 0x0102, ord(key), 1):  # WM_CHAR
            raise RuntimeError(f"Could not select menu mnemonic {key!r}")
    expect("the tab menu to close", lambda: not popups())


def session_setup(profile, origin):
    db = profile / "profiles" / "Default" / "session.sqlite3"
    if not db.is_file():
        return None
    with closing(
        sqlite3.connect(db.as_uri() + "?mode=ro", uri=True, timeout=0.05)
    ) as conn:
        # Read the active window and its tabs from one committed snapshot.
        rows = conn.execute(
            "SELECT kind, payload FROM session_rows WHERE owner = 0 AND kind IN (3, 4)"
        )
        tabs, windows = {}, []
        for kind, payload in rows:
            item = json.loads(payload)
            if kind == 3:
                windows.append(item)
            else:
                tabs[item["url"].removeprefix(origin)] = item
    if len(windows) != 1 or tabs.keys() != set(PAGES):
        return None
    window = windows[0]
    if (
        window["active"] == tabs[SELECTED]["id"]
        and window["split"] == tabs[PANE]["id"]
        and tabs[KEPT]["keep_awake"]
    ):
        return {
            "selected": SELECTED,
            "split": PANE,
            "keep_awake": KEPT,
            "control": CONTROL,
        }
    return None


def check(job, server, profile, origin, report):
    deadline = job.started + 10

    def requests():
        with server.lock:
            return dict(server.hits)

    def expect(description, condition):
        result = runner.wait_for(condition, deadline - time.perf_counter(), 0.025)
        if not result:
            raise RuntimeError(
                f"Expected {description}. Fixture requests: {requests()}"
            )
        return result

    frame = expect("an owned Astra window", lambda: job.main_window("Astra"))

    def page(path, visit=1):
        caption = title(path, visit) + " — Astra"
        expect(
            caption,
            lambda: requests().get(path) == visit and job.owned_title(frame) == caption,
        )

    def select(path, visit=1):
        job.key(frame, ord("1") + PAGES.index(path), (CTRL,))
        page(path, visit)

    page(SELECTED)
    for path in PAGES[1:] + (SELECTED,):
        select(path)
    tab_menu(job, frame, KEPT, "yk", expect)  # Tab memor&y > &Keep tab awake
    tab_menu(job, frame, PANE, "s", expect)  # Show in &split view
    report["setup"] = expect(
        "the committed tab roles", lambda: session_setup(profile, origin)
    )
    report["panes_before"] = expect(
        "two visible panes", lambda: split_bounds(job, frame)
    )
    page(SELECTED)
    initial = dict.fromkeys(PAGES, 1)
    report["before"] = requests()
    if report["before"] != initial:
        raise RuntimeError("Expected one initial request per fixture")

    job.key(frame, 0x77, (CTRL, SHIFT))  # Ctrl+Shift+F8
    time.sleep(0.7)  # Give the asynchronous reclaim probe time before reselection.
    page(SELECTED)
    report["panes_after"] = split_bounds(job, frame)
    report["before_reselection"] = requests()
    if (
        report["panes_after"] != report["panes_before"]
        or report["before_reselection"] != initial
    ):
        raise RuntimeError(
            "Reclaim changed the visible split panes or navigated a fixture"
        )

    select(CONTROL, 2)
    for path in (KEPT, PANE, SELECTED):
        select(path)
    report["after_reselection"] = requests()
    if report["after_reselection"] != {**initial, CONTROL: 2}:
        raise RuntimeError("Expected only the ordinary hidden control to reload")


def run(exe, report):
    with exe.open("rb") as stream:
        report.update(exe=str(exe), sha256=runner.hashlib_file(stream))
    browser = runner.Browser("Astra", exe, runner.browser_version(exe))
    runner.verify_profile_policy(browser)
    profile = runner.disposable_profile()
    try:
        with ThreadingHTTPServer(("127.0.0.1", 0), Article) as server:
            server.lock = Lock()
            server.hits = Counter()
            origin = f"http://127.0.0.1:{server.server_port}"
            urls = [origin + path for path in PAGES]
            argv, env = runner.browser_command(browser, profile, urls, "fresh")
            worker = Thread(target=server.serve_forever, args=(0.05,), daemon=True)
            worker.start()
            try:
                with runner.Job(runner.Windows(), argv, env) as job:
                    check(job, server, profile, origin, report)
            finally:
                server.shutdown()
                worker.join()
    finally:
        report["profile_removed"] = runner.remove_profile(profile)
    if not report["profile_removed"]:
        raise RuntimeError(f"Could not remove the disposable profile {profile}")


def main():
    started = time.perf_counter()
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=Path("out/reclaim-split"))
    args = parser.parse_args()
    exe = args.exe.resolve(strict=True)
    args.out.mkdir(parents=True, exist_ok=True)
    report = {"status": "failed", "action": "Ctrl+Shift+F8"}
    try:
        run(exe, report)
        report["status"] = "passed"
    except Exception as error:
        report["error"] = str(error)
        raise
    finally:
        report["seconds"] = round(time.perf_counter() - started, 3)
        (args.out / "results.json").write_text(
            json.dumps(report, indent=2) + "\n", encoding="utf-8"
        )
    print(
        f"Manual reclaim split and keep-awake checks passed in {report['seconds']:.2f}s"
    )


if __name__ == "__main__":
    main()
