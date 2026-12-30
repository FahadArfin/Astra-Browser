"""Crash and recover an Astra session on the isolated test desktop."""

import argparse
from contextlib import closing
import ctypes
from ctypes import wintypes as w
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import sys
import time
from types import SimpleNamespace

from isolated_checks import check_desktop
from msaa_live import ROLE_MENU_BUTTON, client_for
from smoke import VK_CONTROL, WM_GETTEXT
from tabflows import WM_CHAR, fixture_title, loopback_tabs

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "benchmarks"))
from runner import (  # noqa: E402
    Browser, Job, Windows, browser_command, define, disposable_profile,
    remove_profile, verify_profile_policy, wait_for,
)


RECOVERY_TITLE = "Astra"
RECOVERY_QUESTION, RECOVERY_SUMMARY = 102, 103
TDM_CLICK_BUTTON, START_FRESH = 0x0466, 101
WM_CLOSE, IDNO = 0x0010, 7
WM_COMMAND, IDOK = 0x0111, 1
LB_SETCURSEL = 0x0186
WAIT_TIMEOUT, CRASH_EXIT_CODE = 258, 125
PAGES = (1, 2)
WINDOW, TAB, GROUP = 3, 4, 5
CLOSED_WINDOW, CLOSED_WINDOW_TAB, CLOSED_WINDOW_GROUP = 7, 8, 9


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def wait(job, description, check):
    def running():
        require(job.api.wait_handle(job.process.process, 0) == WAIT_TIMEOUT,
                f"Owned Astra process exited while waiting for {description}")
        return check()

    result = wait_for(running, job.started + 11 - time.perf_counter(), 0.035)
    require(result, f"Timed out waiting for {description}")
    return result


def owned_window(job, class_name, title=None, exclude=None):
    found = []

    @job.api.callback
    def visit(hwnd, _):
        if (hwnd != exclude and job.api.pid(hwnd) == job.process.pid and job.api.visible(hwnd)
                and job.api.class_name(hwnd) == class_name
                and (title is None or job.owned_title(hwnd) == title)):
            found.append(hwnd)
        return True

    # The isolated desktop may have no windows until Astra creates its dialog or menu.
    job.api.enum_windows(visit, 0)
    return found[0] if len(found) == 1 else None


def dialog(job, title):
    return owned_window(job, "#32770", title)


def require_owned(job, hwnd):
    require(job.api.pid(hwnd) == job.process.pid and job.process.pid in job.pids(),
            "Native control does not belong to the test process")


def send(job, hwnd, message, wparam=0, lparam=0):
    require_owned(job, hwnd)
    result = ctypes.c_size_t()
    if not job.api.send(hwnd, message, wparam, lparam, 0x23, 750, ctypes.byref(result)):
        raise ctypes.WinError(ctypes.get_last_error())
    return ctypes.c_ssize_t(result.value).value


def answer(job, report, choice, count):
    hwnd = wait(job, "the native crash recovery dialog", lambda: dialog(job, RECOVERY_TITLE))
    require(not job.api.find_child(hwnd, None, "ListBox", None), "Unexpected recovery list")
    user = ctypes.WinDLL("user32", use_last_error=True)
    get_item = define(user, "GetDlgItem", [w.HWND, ctypes.c_int], w.HWND)
    tab_label = "tab" if count == 1 else "tabs"
    for identifier, class_name, caption in (
        (RECOVERY_QUESTION, "Static", "Restore tabs?"),
        (RECOVERY_SUMMARY, "Static", f"{count} {tab_label} from your last session"),
        (IDOK, "Button", "Yes"),
        (IDNO, "Button", "No"),
    ):
        item = get_item(hwnd, identifier)
        require(item and job.api.class_name(item) == class_name, f"Missing {caption}")
        text = ctypes.create_unicode_buffer(128)
        send(job, item, WM_GETTEXT, len(text), ctypes.addressof(text))
        require(text.value == caption, f"Expected {caption!r}, found {text.value!r}")
    if choice is None:
        require(job.post_owned(hwnd, WM_CLOSE), "Could not dismiss recovery")
    else:
        require(job.post_owned(hwnd, WM_COMMAND, choice), "Could not answer recovery")
    report.setdefault("responses", []).append({None: "dismiss", IDOK: "Yes", IDNO: "No"}[choice])


def organize_tabs(job, frame):
    browser = SimpleNamespace(require_owned=lambda hwnd: require_owned(job, hwnd))
    with client_for(SimpleNamespace(browser=browser), frame) as client:
        client.invoke(client.find(client.children(), "Astra menu", ROLE_MENU_BUTTON, prefix=True))
    root = wait(job, "the Astra menu", lambda: owned_window(job, "#32768"))
    require(job.post_owned(root, WM_CHAR, ord("t"), 1), "Could not open Tabs and workspaces")
    submenu = wait(job, "the Tabs and workspaces menu",
                   lambda: owned_window(job, "#32768", exclude=root))
    require(job.post_owned(submenu, WM_CHAR, ord("o"), 1), "Could not invoke Organize tabs by site")
    suggestions = wait(job, "site group suggestions", lambda: dialog(job, "Suggested tab groups"))
    results = job.api.find_child(suggestions, None, "ListBox", None)
    require(results and send(job, results, LB_SETCURSEL) == 0, "Could not select the suggested site")
    require(job.post_owned(suggestions, WM_COMMAND, IDOK), "Could not review the suggested group")
    review = wait(job, "the site group review", lambda: dialog(job, "Create tab group?"))
    require(job.post_owned(review, WM_COMMAND, IDOK), "Could not create the suggested group")


def read_session(database):
    if not database.is_file():
        return None
    try:
        with closing(sqlite3.connect(database.as_uri() + "?mode=ro", uri=True, timeout=0.25)) as db:
            db.execute("BEGIN")
            dirty = db.execute("SELECT dirty FROM run_state WHERE id = 1").fetchone()
            settings = db.execute(
                "SELECT payload FROM session_rows WHERE kind = 0 AND owner = 0 AND position = 0"
            ).fetchone()
            records = db.execute(
                "SELECT kind, owner, position, payload FROM session_rows "
                "WHERE kind BETWEEN 3 AND 9 ORDER BY kind, owner, position"
            ).fetchall()
    except sqlite3.OperationalError as error:
        if "locked" in str(error) or "no such table" in str(error):
            return None
        raise
    if not (dirty and settings and records):
        return None
    settings = json.loads(settings[0])
    live = {WINDOW: [], TAB: [], GROUP: []}
    other = []
    for kind, owner, position, payload in records:
        if kind in live and owner == 0 and position == len(live[kind]):
            live[kind].append(json.loads(payload))
        else:
            other.append([kind, owner, position, json.loads(payload)])
    return {"dirty": dirty[0], "first_run": settings["first_run"], "restore": settings["restore"],
            "windows": live[WINDOW], "tabs": live[TAB], "groups": live[GROUP],
            "other_session_rows": other}


def start(browser, profile, server, desktop, urls):
    argv, env = browser_command(browser, profile, urls, "fresh" if urls else "restore")
    # The same flag bypasses the welcome prompt and crash recovery in Astra.
    argv.remove("--no-first-run")
    env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = (
        f"--disable-background-networking --proxy-server=http://127.0.0.1:{server.server_port}"
    )
    return Job(Windows(), argv, env, desktop=desktop)


def crash(job):
    require(job.process.pid in job.pids() and job.api.wait_handle(job.process.process, 0) == WAIT_TIMEOUT,
            "Astra must still be running in the job created by this fixture")
    if not job.api.terminate_job(job.handle, CRASH_EXIT_CODE):
        raise ctypes.WinError(ctypes.get_last_error())
    require(job.api.wait_handle(job.process.process, 4000) == 0
            and wait_for(lambda: not job.pids(), 1), "The fixture job did not stop")
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    get_exit_code = define(kernel, "GetExitCodeProcess", [w.HANDLE, ctypes.POINTER(w.DWORD)])
    code = w.DWORD()
    if not get_exit_code(job.process.process, ctypes.byref(code)):
        raise ctypes.WinError(ctypes.get_last_error())
    require(code.value == CRASH_EXIT_CODE, f"Unexpected owned Astra exit code {code.value}")
    return code.value


def run(exe, server, profile, report):
    browser = Browser("Astra", exe, "")
    verify_profile_policy(browser)
    desktop = os.environ["ASTRA_DIAGNOSTIC_DESKTOP"]
    database = profile / "profiles" / "Default" / "session.sqlite3"
    urls = [server.url(page) for page in PAGES]

    def requests():
        with server.lock:
            return dict(server.documents)

    def page_matches(job, hwnd, page, revision):
        ready = server.observed(page)
        return (ready is not None and ready.document == revision
                and job.owned_title(hwnd) == f"{fixture_title(page, revision)} \u2014 Astra")

    def committed_before_crash():
        session = read_session(database)
        if (session and session["dirty"] == 1 and session["first_run"] is False and session["restore"]
                and len(session["windows"]) == len(session["groups"]) == 1
                and not session["other_session_rows"]):
            tabs = session["tabs"]
            group = session["groups"][0]
            if ([tab["url"] for tab in tabs] == urls
                    and [tab["title"] for tab in tabs] == [fixture_title(page, 1) for page in PAGES]
                    and [tab["group"] for tab in tabs] == [group["id"]] * len(PAGES)
                    and group["name"] == "127.0.0.1" and not group["collapsed"]
                    and session["windows"][0]["active"] == tabs[1]["id"]):
                return session
        return None

    with start(browser, profile, server, desktop, urls) as job:
        setup = wait(job, "first-run setup", lambda: dialog(job, "Astra setup"))
        require(job.post_owned(setup, TDM_CLICK_BUTTON, START_FRESH), "Could not finish setup")
        frame = wait(job, "the initial frame", lambda: job.main_window("Astra"))
        wait(job, "the first fixture page after setup",
             lambda: not dialog(job, "Astra setup") and page_matches(job, frame, 1, 1))
        job.key(frame, ord("2"), (VK_CONTROL,))
        wait(job, "the second active fixture page", lambda: page_matches(job, frame, 2, 1))
        organize_tabs(job, frame)
        before = wait(job, "both grouped tabs and the changed selection in SQLite", committed_before_crash)
        require(requests() == {1: 1, 2: 1}, f"Unexpected initial document requests {requests()!r}")
        report["before_crash"] = before
        report["forced_job_exit_code"] = crash(job)

    require(read_session(database) == before, "The forced exit changed the committed dirty session")
    report["post_crash_database_matches"] = True

    def selection_saved(expected_tabs, active):
        session = read_session(database)
        window = before["windows"][0]
        if (session and session["dirty"] == 1 and len(session["windows"]) == 1
                and not session["other_session_rows"]
                and session["windows"][0]["id"] == window["id"]
                and session["windows"][0]["workspace"] == window["workspace"]
                and session["windows"][0]["split"] == window["split"]
                and session["tabs"] == expected_tabs
                and session["groups"] == before["groups"]
                and session["windows"][0]["active"] == active):
            return session
        return None

    def committed_paused():
        session = read_session(database)
        if session and len(session["tabs"]) == 3:
            blank = session["tabs"][2]
            if blank["url"] == "" and blank["id"] not in {tab["id"] for tab in before["tabs"]}:
                return selection_saved([*before["tabs"], blank], blank["id"])
        return None

    with start(browser, profile, server, desktop, []) as job:
        answer(job, report, None, 2)
        frame = wait(job, "the recovered Astra frame", lambda: job.main_window("Astra"))
        paused = wait(job, "exact original tabs behind the active start tab", committed_paused)
        require(job.owned_title(frame) == "New tab \u2014 Astra", "Recovery did not open the native start page")
        address = ctypes.create_unicode_buffer(1024)
        require(send(job, job.astra_address(frame), WM_GETTEXT, len(address), ctypes.addressof(address)) == 0,
                "The recovered start page unexpectedly shows an address")
        require(requests() == {1: 1, 2: 1}, f"A paused tab loaded before selection: {requests()!r}")
        report["paused"] = {"session": paused, "document_requests": requests()}

        job.key(frame, ord("1"), (VK_CONTROL,))
        wait(job, "a new document from the selected saved URL", lambda: page_matches(job, frame, 1, 2))
        expected = [{**paused["tabs"][0], "title": fixture_title(1, 2)}, *paused["tabs"][1:]]
        restored = wait(job, "the restored original tab ID as the active tab",
                        lambda: selection_saved(expected, expected[0]["id"]))
        require(requests() == {1: 2, 2: 1}, f"Unexpected document requests after selection: {requests()!r}")
        report["selected"] = {"session": restored, "document_requests": requests(),
                              "title": job.owned_title(frame)}

        crash(job)

    with start(browser, profile, server, desktop, []) as job:
        answer(job, report, IDOK, 3)
        frame = wait(job, "restored frame", lambda: job.main_window("Astra"))
        wait(job, "active tab reloaded", lambda: page_matches(job, frame, 1, 3))
        expected[0]["title"] = fixture_title(1, 3)
        accepted = wait(job, "preserved selection and group", lambda: selection_saved(expected, expected[0]["id"]))
        require(requests() == {1: 3, 2: 1}, "Background page reloaded")
        report["accepted"] = {"session": accepted, "document_requests": requests()}
        crash(job)

    with start(browser, profile, server, desktop, []) as job:
        answer(job, report, IDNO, 3)
        frame = wait(job, "fresh frame", lambda: job.main_window("Astra"))
        archived = [
            [CLOSED_WINDOW, 0, 0, accepted["windows"][0]],
            *[[CLOSED_WINDOW_TAB, 0, i, tab] for i, tab in enumerate(accepted["tabs"])],
            [CLOSED_WINDOW_GROUP, 0, 0, accepted["groups"][0]],
        ]

        def fresh():
            state = read_session(database)
            if not state:
                return None
            # Closed history can add ordering metadata to the saved payloads.
            archive_rows = [
                [kind, owner, position, {key: value for key, value in payload.items() if key != "closed_order"}]
                for kind, owner, position, payload in state["other_session_rows"]
            ]
            if (state["dirty"] == 1 and len(state["windows"]) == len(state["tabs"]) == 1
                    and not state["tabs"][0]["url"] and not state["groups"]
                    and state["windows"][0]["active"] == state["tabs"][0]["id"]
                    and archive_rows == archived
                    and job.owned_title(frame) == "New tab \u2014 Astra"):
                return state
            return None

        rejected = wait(job, "fresh tab and the original window, tabs and group in closed history", fresh)
        require(requests() == {1: 3, 2: 1}, "No reloaded a saved page")
        report["rejected"] = {"session": rejected, "document_requests": requests()}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()
    exe = args.exe.resolve()
    if os.name != "nt" or not exe.is_file() or exe.name.lower() != "astra.exe":
        parser.error("Run on Windows with an Astra executable")
    check_desktop()
    args.out.mkdir(parents=True, exist_ok=True)
    with exe.open("rb") as source:
        report = {"sha256": hashlib.file_digest(source, "sha256").hexdigest(), "status": "failed"}
    profile = disposable_profile()
    try:
        with loopback_tabs() as server:
            run(exe, server, profile, report)
        report["status"] = "passed"
    except Exception as error:
        report["error"] = str(error)
        raise
    finally:
        report["profile_removed"] = remove_profile(profile)
        if not report["profile_removed"]:
            report.update(status="failed", error="The disposable profile could not be removed")
        (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print("Astra crash recovery passed with dismissal, Yes and No")
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
