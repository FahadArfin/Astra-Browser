"""Verify Astra's native migration wizard on an isolated Windows desktop."""

import argparse
from contextlib import contextmanager
import ctypes
from ctypes import wintypes
import hashlib
import json
import os
from pathlib import Path
import time

from features import ChildProcess
from isolated_checks import check_desktop
from portable_launcher import launcher_environment
from renderer_recovery import Job, Windows, command_args
from smoke import FRAME_CLASS, Native, SmokeFailure, WM_SETTEXT, bind
from wizard import (
    BM_CLICK, CHOOSE_FILE, COMMIT, EDIT1, FILENAME_COMBO, FILE_TITLE, HISTORY,
    IDOK, REVIEW_TITLE, SELECT_TITLE, SOURCE_TITLE, WORKSPACE, WizardBrowser,
    assert_equal, disposable_workspace, read_session, run_server,
)


COLLECT_EXPORTS, ADD_EXPORTS = 107, 108
MERGE, NEW, PROFILE_NAME, CHOOSE_WINDOWS = 114, 115, 116, 122
WINDOWS, WINDOW_STATUS = 200, 201
LB_GETTEXT, LB_GETCOUNT, LB_SETSEL = 0x0189, 0x018B, 0x0185
WM_COMMAND, LBN_SELCHANGE = 0x0111, 1
DESTINATION = "Migrated fixture"
PROGRESS_TITLE = "Import from Edge or Chrome"
DUPLICATES = 25_000
VISIT_TIME = 1_767_225_600_000


class MigrationBrowser(WizardBrowser):
    def __init__(self, job):
        self.job = job
        self.native = Native()
        self.process = ChildProcess(job.process.pid)
        self.timeout = 6
        user = ctypes.WinDLL("user32", use_last_error=True)
        self.enum_children = bind(
            user, "EnumChildWindows", wintypes.BOOL, wintypes.HWND,
            self.native.enumerator, wintypes.LPARAM,
        )
        self.control_id = bind(user, "GetDlgCtrlID", ctypes.c_int, wintypes.HWND)
        self.get_parent = bind(user, "GetParent", wintypes.HWND, wintypes.HWND)
        self.is_enabled = bind(user, "IsWindowEnabled", wintypes.BOOL, wintypes.HWND)

    def tasks(self, title):
        for hwnd in self.owned_windows():
            if self.class_of(hwnd) == "#32770" and self.caption(hwnd) == title:
                yield hwnd

    def task(self, title):
        return next(self.tasks(title), None)

    def task_controls(self, hwnd):
        controls = []
        for child in self.owned_windows(hwnd):
            control_class = self.class_of(child)
            identifier = self.control_id(child)
            label = self.edit_text(child) if control_class.lower() in ("static", "button", "syslink") else ""
            controls.append((control_class, identifier, label))
        return controls

    def task_stage(self, title, *labels, exclude=None):
        for hwnd in self.tasks(title):
            try:
                buttons = {label for cls, _, label in self.task_controls(hwnd) if cls.lower() == "button"}
            except (OSError, SmokeFailure):
                continue
            if all(label in buttons for label in labels) and exclude not in buttons:
                return hwnd
        return None

    def wait_stage(self, title, *labels):
        try:
            return self.wait(f"wizard actions {labels!r}", lambda: self.task_stage(title, *labels))
        except SmokeFailure as error:
            controls = [self.task_controls(hwnd) for hwnd in self.tasks(title)]
            raise SmokeFailure(f"{error} Owned controls for {title!r}: {controls!r}") from error

    def pick(self, path):
        hwnd = self.dialog(FILE_TITLE)

        def filename():
            for child in self.owned_windows(hwnd):
                if self.class_of(child) != "Edit" or not self.is_enabled(child):
                    continue
                if self.control_id(child) == EDIT1:
                    return child
                owner = self.get_parent(child)
                while owner and owner != hwnd and self.owns(owner):
                    if self.control_id(owner) == FILENAME_COMBO:
                        return child
                    owner = self.get_parent(owner)
            return None

        self.set_text(self.wait("the export filename entry", filename), str(path))
        self.post(self.control(hwnd, IDOK), BM_CLICK)

    def set_text(self, hwnd, text):
        if not self.send(hwnd, WM_SETTEXT, 0, ctypes.create_unicode_buffer(text)):
            raise SmokeFailure("The wizard rejected the fixture text")
        assert_equal(self.edit_text(hwnd), text, "Wizard field value")

    def next_stage(self, stage, find, progress):
        deadline = time.monotonic() + self.timeout
        while time.monotonic() < deadline:
            self.ensure_running()
            if terminal := find():
                return terminal
            dialog = self.task(PROGRESS_TITLE)
            if dialog and stage not in progress:
                progress[stage] = {"title": PROGRESS_TITLE, "native_progress_control": False}
                try:
                    progress[stage]["native_progress_control"] = any(
                        self.class_of(child).lower() == "msctls_progress32"
                        for child in self.owned_windows(dialog)
                    )
                except (OSError, SmokeFailure):
                    # This dialog can close as soon as its worker finishes.
                    pass
            time.sleep(0.01)
        controls = [self.task_controls(hwnd) for hwnd in self.tasks(SOURCE_TITLE)]
        raise SmokeFailure(f"Timed out waiting for the wizard after {stage}. Source page controls: {controls!r}")

    def choose_windows(self, select):
        self.post(self.control(select, CHOOSE_WINDOWS), BM_CLICK)
        dialog = self.dialog("Choose source windows")
        listing = self.control(dialog, WINDOWS)
        status = self.control(dialog, WINDOW_STATUS)
        dummy = ctypes.create_unicode_buffer(1)
        assert_equal(self.send(listing, LB_GETCOUNT, 0, dummy), 3, "Source windows")
        assert_equal(self.edit_text(status), "3 of 3 windows selected", "Initial window selection")
        labels = []
        origins = ("1. Microsoft Edge · Edge fixture", "2. Google Chrome · Chrome fixture")
        for index, origin in enumerate((origins[0], origins[0], origins[1])):
            buffer = ctypes.create_unicode_buffer(512)
            self.send(listing, LB_GETTEXT, index, buffer)
            if origin not in buffer.value or f"Window {index + 1} ·" not in buffer.value:
                raise SmokeFailure(f"Missing source origin on window {index + 1}: {buffer.value!r}")
            labels.append(buffer.value)
        # Change the real multi-select list and deliver its standard change notification.
        self.post(listing, LB_SETSEL, 0, 0)
        self.post(dialog, WM_COMMAND, WINDOWS | (LBN_SELCHANGE << 16), listing)
        self.wait("the window exclusion to appear", lambda: self.edit_text(status) == "2 of 3 windows selected")
        self.post(self.control(dialog, IDOK), BM_CLICK)
        self.wait("the window selection to reach the preview", lambda: "2 of 3 windows selected" in
                  self.edit_text(self.control(select, WORKSPACE)))
        return labels


@contextmanager
def launch(api, exe, root, port):
    root.mkdir()
    env = launcher_environment(root, port)
    # All exported addresses are numeric loopback URLs. The fixture proxy
    # for Default is deliberately forbidden in a newly named profile.
    if root.name == "create":
        env.pop("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS", None)
    args = [str(exe), "--data-dir", str(root / "astra")]
    with Job(api, args, env, desktop=os.environ["ASTRA_DIAGNOSTIC_DESKTOP"]) as job:
        browser = MigrationBrowser(job)
        try:
            yield browser
        finally:
            browser.process.close(browser.process.handle)


def fixture(root, server):
    def window(window_id, first, count):
        return {
            "id": window_id,
            "focused": window_id == 10,
            "bounds": [30 + first * 5, 60, 700, 550],
            "groups": [],
            "tabs": [
                {
                    "id": 100 + index + first,
                    "url": server.url(f"imported/{index + first}"),
                    "index": index,
                    "active": index == count - 1,
                    "title": f"Fixture tab {index + first}",
                }
                for index in range(count)
            ],
        }

    def visit(browser, timestamp):
        return {
            "title": f"{browser} fixture visit",
            "url": server.url(f"history/{browser.lower()}"),
            "lastVisitTime": timestamp,
        }

    edge_visit = visit("Edge", VISIT_TIME)
    chrome_visit = visit("Chrome", VISIT_TIME + 2)
    edge = {
        "version": 1, "source": "edge", "profileName": "Edge fixture",
        "windows": [window(10, 0, 1), window(11, 1, 2)],
        # Enough real parser and preview work to observe both busy stages.
        "history": [visit("Edge", VISIT_TIME - 1)] * DUPLICATES + [edge_visit],
    }
    chrome = {
        "version": 1, "source": "chrome", "profileName": "Chrome fixture",
        "windows": [window(10, 3, 1)], "history": [chrome_visit],
    }
    paths = [root / source["source"] / f'{source["source"]}-fixture.json' for source in (edge, chrome)]
    for path, source in zip(paths, (edge, chrome)):
        path.parent.mkdir()
        path.write_text(json.dumps(source), encoding="utf-8")
    return paths, (edge, chrome), (edge_visit, chrome_visit)


def stored_windows(rows):
    windows = {}
    ordered = sorted(rows.items())
    for (kind, _, position), header in ordered:
        if kind != 3:
            continue
        tabs = [tab for (kind, owner, _), tab in ordered if kind == 4 and owner == position]
        active = [tab["url"] for tab in tabs if tab["id"] == header["active"]]
        assert_equal(len(active), 1, "Active tab in a persisted window")
        windows[header["id"]] = (tuple(tab["url"] for tab in tabs), active[0])
    return windows


def window_layout(window):
    tabs = window["tabs"]
    return (tuple(tab["url"] for tab in tabs), next(tab["url"] for tab in tabs if tab["active"]))


def history(rows):
    return sorted((item["url"], item["title"], item["timestamp"]) for key, item in rows.items()
                  if key[0] == 11 and "/history/" in item["url"])


def expected_history(*entries):
    return sorted((entry["url"], entry["title"], entry["lastVisitTime"]) for entry in entries)


def checkpoint_state(path):
    state = read_session(path)
    return state if state and state[1] else None


def session_path(root, profile):
    return root / "astra" / "profiles" / profile / "session.sqlite3"


def import_merge(api, exe, workspace, server, paths, sources, visits):
    root = workspace / "merge"
    database = session_path(root, "Default")
    progress = {}
    with launch(api, exe, root, server.server_port) as browser:
        welcome = browser.dialog("Astra setup")
        baseline, before_checkpoint = browser.wait("the original session", lambda: read_session(database))
        assert_equal(before_checkpoint, None, "Initial merge checkpoint")
        browser.click_task(welcome, CHOOSE_FILE)
        browser.click_task(browser.dialog(SOURCE_TITLE), COLLECT_EXPORTS)
        browser.pick(paths[0])
        collection = browser.wait_stage(SOURCE_TITLE, "Continue", "Add exports…")
        browser.click_task(collection, ADD_EXPORTS)
        browser.pick(paths[1])
        collection = browser.wait_stage(SOURCE_TITLE, "Continue", "Add exports…")
        browser.click_task(collection, IDOK)
        source_review = browser.next_stage(
            "Reading your exports",
            lambda: browser.task_stage(SOURCE_TITLE, "Continue", "Back", exclude="Add exports…"),
            progress,
        )
        browser.click_task(source_review, IDOK)
        select = browser.dialog(SELECT_TITLE)
        browser.category(select, MERGE, initially_checked=True)
        browser.category(select, HISTORY, initially_checked=True)
        labels = browser.choose_windows(select)
        browser.post(browser.control(select, IDOK), BM_CLICK)
        review = browser.next_stage(
            "Preparing the import preview", lambda: browser.task(REVIEW_TITLE), progress,
        )
        _, preview_checkpoint = read_session(database)
        assert_equal(preview_checkpoint, None, "Checkpoint before merge confirmation")
        browser.click_task(review, COMMIT)
        browser.verify_report(
            [
                "Windows · 2 transferred · 0 duplicates · 0 unsupported · 1 not selected",
                f"History entries · 2 transferred · {DUPLICATES} duplicates · 0 unsupported · 0 not selected",
            ],
            [data["profileName"] for data in sources] + [visit["url"] for visit in visits],
        )
        rows, _ = browser.wait("the committed merge session", lambda: checkpoint_state(database))
        prior_windows = stored_windows(baseline)
        windows = stored_windows(rows)
        assert_equal({owner: windows.get(owner) for owner in prior_windows}, prior_windows,
                     "Windows retained by merge")
        imported = sorted(value for owner, value in windows.items() if owner not in prior_windows)
        assert_equal(imported, sorted([window_layout(sources[0]["windows"][1]),
                                      window_layout(sources[1]["windows"][0])]),
                     "Imported Edge and Chrome windows and active tabs")
        assert_equal(history(rows), expected_history(*visits), "Persisted history and newest duplicate time")
        browser.wait("the original frame and two merged frames", lambda: len(browser.frames()) == 3)
        return {"source_window_labels": labels, "windows": 2, "deselected_windows": 1,
                "history_entries": 2, "history_duplicates": DUPLICATES,
                "progress_stages_observed": list(progress), "progress_dialogs": progress}


def import_new(api, exe, workspace, server, path, source, visit):
    root = workspace / "create"
    original_db = session_path(root, "Default")
    new_db = session_path(root, DESTINATION)
    with launch(api, exe, root, server.server_port) as browser:
        welcome = browser.dialog("Astra setup")
        baseline, _ = browser.wait("the original profile", lambda: read_session(original_db))
        browser.click_task(welcome, CHOOSE_FILE)
        browser.choose_export(path)
        select = browser.dialog(SELECT_TITLE)
        browser.click_checkbox(select, NEW, initially_checked=False)
        browser.set_text(browser.control(select, PROFILE_NAME), DESTINATION)
        browser.post(browser.control(select, IDOK), BM_CLICK)
        review = browser.dialog(REVIEW_TITLE)
        assert_equal(new_db.exists(), False, "New profile database before confirmation")
        browser.click_task(review, COMMIT)
        browser.verify_report([
            "Windows · 1 transferred · 0 duplicates · 0 unsupported · 0 not selected",
            "History entries · 1 transferred · 0 duplicates · 0 unsupported · 0 not selected",
        ], [source["profileName"], visit["url"]])
        rows, _ = browser.wait("the separate profile session", lambda: checkpoint_state(new_db))
        assert_equal(list(stored_windows(rows).values()), [window_layout(source["windows"][0])],
                     "New profile workspace")
        assert_equal(history(rows), expected_history(visit), "New profile history")
        original, checkpoint = read_session(original_db)
        assert_equal(checkpoint, None, "Original profile checkpoint after creating a separate profile")
        assert_equal(stored_windows(original), stored_windows(baseline), "Original profile workspace")
        assert_equal(history(original), [], "Original profile history")
        diagnostics = set()
        try:
            browser.wait("the launched imported profile", lambda: launched_profile(browser.job, exe, root, diagnostics))
        except SmokeFailure as error:
            raise SmokeFailure(f"{error}. Owned process checks {diagnostics}") from error
        return {"profile": DESTINATION, "windows": 1, "history_entries": 1, "launched": True}


def launched_profile(job, exe, root, diagnostics):
    pids = set(job.pids()) - {job.process.pid}
    windows = job.api.windows(pids)
    diagnostics.add((len(pids), tuple((job.api.class_name(h), job.owned_title(h)[:100]) for h in windows)))
    for hwnd in windows:
        if job.api.class_name(hwnd) != FRAME_CLASS:
            continue
        pid = job.api.pid(hwnd)
        if pid not in job.pids():
            continue
        child = ChildProcess(pid)
        try:
            if child.poll() is None and pid in job.pids():
                argv = command_args(child.handle)
                matches = len(argv) == 5 and argv[1] == "--data-dir" and argv[3:] == ["--profile", DESTINATION]
                diagnostics.add((len(argv), matches, Path(argv[0]) == exe, len(argv) >= 3 and Path(argv[2]) == root / "astra"))
                if (matches and Path(argv[0]).samefile(exe) and Path(argv[2]).samefile(root / "astra")):
                    return True
        finally:
            child.close(child.handle)
    return False


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()
    check_desktop()
    exe = args.exe.resolve(strict=True)
    args.out.mkdir(parents=True, exist_ok=True)
    with exe.open("rb") as stream:
        checksum = hashlib.file_digest(stream, "sha256").hexdigest()
    with disposable_workspace() as workspace, run_server() as server:
        paths, sources, visits = fixture(workspace, server)
        api = Windows()
        merge = import_merge(api, exe, workspace, server, paths, sources, visits)
        separate = import_new(api, exe, workspace, server, paths[1], sources[1], visits[1])
    report = {
        "sha256": checksum,
        "sources": "Self-generated local Edge and Chrome companion-format exports",
        "installed_browser_round_trip": False,
        "merge": merge,
        "create_profile": separate,
    }
    (args.out / "migration-result.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print("PASS  Imported selected Edge and Chrome fixture windows and history into disposable Astra profiles", flush=True)


if __name__ == "__main__":
    main()
