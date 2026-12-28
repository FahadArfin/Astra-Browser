"""Exercise Astra's import wizard, preference consent, lazy tab loading, and rollback on Windows.

    python tests/wizard.py --exe target/release/astra.exe --out out/wizard

The fixture uses synthetic loopback addresses and a disposable Astra profile.
Only HWNDs owned by the launched browser receive messages.
"""

import argparse
from collections import Counter
from contextlib import closing, contextmanager
import ctypes
from ctypes import wintypes
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import shutil
import sqlite3
import stat
import subprocess
import sys
import tempfile
import threading
import time

from msaa_live import click_main_menu
from smoke import Browser, Native, SmokeFailure, bind, WM_CLOSE, WM_GETTEXT, WM_SETTEXT


TABS = 100
ACTIVE = 36
WM_CONTEXTMENU = 0x007B
WM_CHAR = 0x0102
TDM_CLICK_BUTTON = 0x0466
BM_CLICK = 0x00F5
BM_GETCHECK = 0x00F0
IDOK = 1
CHOOSE_FILE = 100
ROLLBACK = 102
BACK = 103
COMMIT = 104
TRANSFER_DETAILS = 105
DETAIL_TEXT = 100
WORKSPACE = 110
HISTORY = 112
SEARCH_ENGINE = 119
HOME_PAGE = 120
DEFAULT_ZOOM = 121
FILENAME_COMBO = 0x047C
EDIT1 = 0x0480
SOURCE_TITLE = "Import from Edge or Chrome · 1 of 3"
SELECT_TITLE = "Import from Edge or Chrome · 2 of 3"
REVIEW_TITLE = "Import from Edge or Chrome · 3 of 3"
FILE_TITLE = "Select the companion JSON export"
REPORT_TITLE = "Import report"
SIGN_IN_NOTICE = "Your Edge or Chrome sign-ins stay in their original profile."
OPEN_NOTICE = "Opening imported pages sends the usual requests to those sites."
WORKSPACE_PREFIX = "astra-wizard-"


SOURCE_FIXTURE_TITLE = "Astra import fixture"
RESTORED_FIXTURE_TITLE = "Astra restored import fixture"


class FixtureServer(ThreadingHTTPServer):
    daemon_threads = True

    def __init__(self):
        self.visits = Counter()
        self.restored_fixture_paths = set()
        self.lock = threading.Lock()
        super().__init__(("127.0.0.1", 0), PageHandler)

    def url(self, path):
        return f"http://127.0.0.1:{self.server_port}/{path}"

    def expect_restored_documents(self, paths):
        with self.lock:
            self.restored_fixture_paths.update(paths)

    def counts(self):
        with self.lock:
            return dict(self.visits)


class PageHandler(BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path.startswith("/imported/") and self.path.removeprefix("/imported/").isdigit():
            with self.server.lock:
                self.server.visits[self.path] += 1
                restored = self.path in self.server.restored_fixture_paths
            title = RESTORED_FIXTURE_TITLE if restored else SOURCE_FIXTURE_TITLE
            body = f"<!doctype html><title>{title}</title><p>Loopback fixture</p>".encode("ascii")
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Cache-Control", "no-store")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
        else:
            self.send_error(404)

    def do_CONNECT(self):
        self.send_error(403)

    def log_message(self, *_):
        pass


@contextmanager
def run_server():
    with FixtureServer() as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield server
        finally:
            server.shutdown()
            thread.join()


@contextmanager
def disposable_workspace():
    temp_root = Path(tempfile.gettempdir()).resolve(strict=True)
    workspace = Path(tempfile.mkdtemp(prefix=WORKSPACE_PREFIX, dir=temp_root))
    original = workspace.lstat()
    try:
        yield workspace
    finally:
        # WebView2 can hold a profile file briefly after the Astra process exits.
        deadline = time.monotonic() + 20
        while True:
            try:
                current = workspace.lstat()
            except FileNotFoundError:
                break
            if (
                workspace.parent != temp_root
                or not workspace.name.startswith(WORKSPACE_PREFIX)
                or getattr(current, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT
                or (current.st_dev, current.st_ino) != (original.st_dev, original.st_ino)
                or workspace.resolve(strict=True) != workspace
            ):
                raise SmokeFailure(f"Disposable wizard directory changed identity: {workspace}")
            try:
                shutil.rmtree(workspace)
            except OSError as error:
                # A mapped BrowserMetrics file can surface as access denied
                # until the WebView2 broker releases it. Retry within the
                # existing deadline without changing permissions.
                if getattr(error, "winerror", None) not in (5, 32, 33, 145):
                    raise
                if time.monotonic() >= deadline:
                    raise SmokeFailure(f"Disposable wizard profile is still in use: {workspace}") from error
                time.sleep(0.25)
            else:
                break


def fixture(server):
    tabs = [
        {
            "id": 1000 + index,
            "url": server.url(f"imported/{index}"),
            "title": f"Imported fixture {index}",
            "index": index,
            "active": index == ACTIVE,
            "pinned": index in (0, 1),
            "muted": index in (4, 36, 72),
            "groupId": 7 if 2 <= index < 28 else 8 if 28 <= index < 64 else None,
        }
        for index in range(TABS)
    ]
    return {
        "version": 1,
        "source": "edge",
        "profileName": "Synthetic Edge profile",
        "searchEngine": "Bing",
        "homePage": server.url(""),
        "defaultZoomFactor": 1.25,
        "windows": [{
            "id": 10,
            "focused": True,
            "bounds": [48, 64, 1030, 760],
            "tabs": list(reversed(tabs)),
            "groups": [
                {"id": 7, "title": "Archived", "color": "blue", "collapsed": True},
                {"id": 8, "title": "Reading", "color": "green", "collapsed": False},
            ],
        }],
        "bookmarks": [{
            "title": "Fixture folder",
            "children": [{
                "title": "Nested",
                "children": [
                    {"title": "First bookmark", "url": server.url("bookmark")},
                    {"title": "Duplicate bookmark", "url": server.url("bookmark")},
                ],
            }],
        }],
        "history": [{
            "title": "Skipped history",
            "url": server.url("excluded-history"),
            "lastVisitTime": 1_767_225_600_000.0,
        }],
        "extensions": [{"id": "fixture-extension", "name": "Fixture extension", "version": "1", "enabled": True}],
    }


class WizardBrowser(Browser):
    def __init__(self, exe, profile, out, port, timeout):
        self.native = Native()
        self.timeout = timeout
        user32 = ctypes.WinDLL("user32.dll", use_last_error=True)
        self.enum_children = bind(
            user32, "EnumChildWindows", wintypes.BOOL, wintypes.HWND,
            self.native.enumerator, wintypes.LPARAM,
        )
        self.control_id = bind(user32, "GetDlgCtrlID", ctypes.c_int, wintypes.HWND)
        self.get_parent = bind(user32, "GetParent", wintypes.HWND, wintypes.HWND)
        self.is_enabled = bind(user32, "IsWindowEnabled", wintypes.BOOL, wintypes.HWND)
        flags = (
            "--disable-background-networking "
            f"--proxy-server=http://127.0.0.1:{port} --proxy-bypass-list=127.0.0.1"
        )
        env = {key: value for key, value in os.environ.items() if not key.upper().startswith("WEBVIEW2_")}
        env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = flags
        args = [str(exe), "--data-dir", str(profile)]
        with (out / "process.log").open("wb") as log:
            self.process = subprocess.Popen(
                args, cwd=exe.parent, env=env, stdin=subprocess.DEVNULL,
                stdout=log, stderr=subprocess.STDOUT,
            )

    def class_of(self, hwnd):
        self.require_owned(hwnd)
        text = ctypes.create_unicode_buffer(128)
        self.native.class_name(hwnd, text, len(text))
        return text.value

    def caption(self, hwnd):
        self.require_owned(hwnd)
        text = ctypes.create_unicode_buffer(512)
        self.native.window_title(hwnd, text, len(text))
        return text.value

    def owned_windows(self, parent=None):
        if parent is not None:
            self.require_owned(parent)
        handles = []

        @self.native.enumerator
        def visit(hwnd, _):
            if self.owns(hwnd) and self.native.visible(hwnd):
                handles.append(hwnd)
            return True

        if parent is None:
            self.native.enum_windows(visit, 0)
        else:
            self.enum_children(parent, visit, 0)
        return handles

    def wait(self, description, find):
        deadline = time.monotonic() + self.timeout
        while time.monotonic() < deadline:
            self.ensure_running()
            if result := find():
                return result
            time.sleep(0.07)
        titles = [(self.class_of(hwnd), self.caption(hwnd)) for hwnd in self.owned_windows()]
        raise SmokeFailure(f"Timed out waiting for {description}. Astra windows: {titles!r}")

    def dialog(self, title):
        return self.wait(title, lambda: next((
            hwnd for hwnd in self.owned_windows()
            if self.class_of(hwnd) == "#32770" and self.caption(hwnd) == title
        ), None))

    def control(self, hwnd, control_id):
        return self.wait(f"control {control_id} in {self.caption(hwnd)}", lambda: next((
            child for child in self.owned_windows(hwnd) if self.control_id(child) == control_id
        ), None))

    def click_task(self, hwnd, button):
        self.post(hwnd, TDM_CLICK_BUTTON, button)

    def edit_text(self, hwnd):
        value = ctypes.create_unicode_buffer(4096)
        self.send(hwnd, WM_GETTEXT, len(value), value)
        return value.value

    def choose_export(self, path):
        self.click_task(self.dialog(SOURCE_TITLE), CHOOSE_FILE)
        hwnd = self.dialog(FILE_TITLE)

        def filename_edit():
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

        edit = self.wait("the file name entry", filename_edit)
        if not self.send(edit, WM_SETTEXT, 0, ctypes.create_unicode_buffer(str(path))):
            raise SmokeFailure("The file dialog rejected the synthetic fixture path")
        if Path(self.edit_text(edit)) != path:
            raise SmokeFailure("The file dialog did not hold the selected synthetic fixture path")
        self.post(self.control(hwnd, IDOK), BM_CLICK)

    def category(self, dialog, identifier, initially_checked):
        child = self.control(dialog, identifier)
        if not self.is_enabled(child):
            raise SmokeFailure(f"Import category {identifier} is disabled")
        checked = self.send(child, BM_GETCHECK, 0, ctypes.create_unicode_buffer(1))
        assert_equal(checked, int(initially_checked), f"Initial checkbox state for {identifier}")
        return child

    def click_checkbox(self, dialog, identifier, initially_checked=True):
        child = self.category(dialog, identifier, initially_checked)
        self.post(child, BM_CLICK)
        buffer = ctypes.create_unicode_buffer(1)
        self.wait(f"category {identifier} to toggle",
                  lambda: self.send(child, BM_GETCHECK, 0, buffer) == int(not initially_checked))

    def require_task_text(self, dialog, expected):
        if not any(expected in self.edit_text(child) for child in self.owned_windows(dialog)
                   if self.class_of(child).lower() in ("static", "syslink")):
            raise SmokeFailure("The wizard omitted the migration disclosure")

    def verify_report(self, expected_lines, private_values):
        self.click_task(self.dialog(REPORT_TITLE), TRANSFER_DETAILS)
        details = self.dialog("Astra transfer report")
        text = self.edit_text(self.control(details, DETAIL_TEXT))
        for line in expected_lines:
            if line not in text.splitlines():
                raise SmokeFailure(f"Missing transfer report outcome {line!r}")
        if any(value in text for value in private_values):
            raise SmokeFailure("The transfer report included private source metadata")
        self.post(self.control(details, IDOK), BM_CLICK)
        self.click_task(self.dialog(REPORT_TITLE), IDOK)

    def commit_selection(self, data, *, opt_in, server):
        select = self.dialog(SELECT_TITLE)
        self.click_checkbox(select, HISTORY)
        if not opt_in:
            # Commit bookmarks and inventory without opening another 100 tabs.
            self.click_checkbox(select, WORKSPACE)
        for identifier, value in (
            (SEARCH_ENGINE, data["searchEngine"]),
            (HOME_PAGE, data["homePage"].rstrip("/")),
            (DEFAULT_ZOOM, f"{data['defaultZoomFactor']:.0%}"),
        ):
            child = self.category(select, identifier, initially_checked=False)
            if value not in self.edit_text(child).replace("&", ""):
                raise SmokeFailure(f"Import category {identifier} did not show {value!r}")
            if opt_in:
                self.click_checkbox(select, identifier, initially_checked=False)
        self.post(self.control(select, IDOK), BM_CLICK)
        review = self.dialog(REVIEW_TITLE)
        if opt_in:
            self.require_task_text(review, SIGN_IN_NOTICE)
            self.require_task_text(review, OPEN_NOTICE)
            assert_equal(server.counts(), {}, "Imported pages requested before consent")
        self.click_task(review, COMMIT)
        self.verify_report(
            [
                f"Tabs · {TABS if opt_in else 0} transferred · 0 duplicates · 0 unsupported · "
                f"{0 if opt_in else TABS} not selected",
                "Bookmarks · 1 transferred · 1 duplicates · 0 unsupported · 0 not selected",
                "History entries · 0 transferred · 0 duplicates · 0 unsupported · 1 not selected",
                "Home page · Applied" if opt_in else "Home page · Not selected",
            ],
            [data["profileName"], data["homePage"], "First bookmark", "Fixture extension"],
        )

    def menu_command(self, key):
        frame = self.wait("Astra browser frame", lambda: next(iter(self.frames()), None))
        click_main_menu(self, frame)
        menu = self.wait("the owned browser popup menu", lambda: next((
            hwnd for hwnd in self.owned_windows() if self.class_of(hwnd) == "#32768"
        ), None))
        self.post(menu, WM_CHAR, ord(key), 1)

    def open_import_from_menu(self):
        self.menu_command("i")
        return self.dialog(SOURCE_TITLE)

    def cleanup(self):
        for hwnd in self.owned_windows():
            if self.owns(hwnd) and self.class_of(hwnd) == "#32770":
                self.post(hwnd, WM_CLOSE)
        super().cleanup()


def read_session(path):
    if not path.is_file():
        return None
    try:
        with closing(sqlite3.connect(path.as_uri() + "?mode=ro", timeout=0.3, uri=True)) as db:
            records = db.execute("SELECT kind, owner, position, payload FROM session_rows").fetchall()
            checkpoint = db.execute("SELECT payload FROM import_checkpoint WHERE id = 1").fetchone()
        if records:
            return {(kind, owner, pos): json.loads(payload) for kind, owner, pos, payload in records}, checkpoint
    except sqlite3.OperationalError as error:
        if "locked" not in str(error) and "no such table" not in str(error):
            raise
    return None


def assert_equal(actual, wanted, description):
    if actual != wanted:
        raise SmokeFailure(f"{description} mismatch. Expected {wanted!r}, found {actual!r}")


def layout(rows):
    return {key: item for key, item in rows.items() if 1 <= key[0] <= 12}


def migration_preferences(rows):
    settings = rows[(0, 0, 0)]
    return {
        "search_engine": settings["search"],
        "home_page": settings["home"],
        "default_zoom": settings["default_zoom"],
    }


def verify_import(rows, checkpoint, data):
    expected = sorted(data["windows"][0]["tabs"], key=lambda tab: tab["index"])
    window = next((
        owner for (kind, owner, _), value in rows.items()
        if kind == 4 and value["url"] == expected[ACTIVE]["url"]
    ), None)
    if window is None:
        raise SmokeFailure("The active imported tab is missing from SQLite")
    tabs = [
        value for (kind, owner, _), value in sorted(rows.items())
        if kind == 4 and owner == window
    ]
    groups = [
        value for (kind, owner, _), value in sorted(rows.items())
        if kind == 5 and owner == window
    ]
    header = rows[(3, 0, window)]
    assert_equal(len(tabs), TABS, "Persisted imported tab count")
    assert_equal([tab["url"] for tab in tabs], [tab["url"] for tab in expected], "Imported tab order")
    assert_equal(header["active"], tabs[ACTIVE]["id"], "Selected tab")
    assert_equal([tab["pinned"] for tab in tabs], [tab["pinned"] for tab in expected], "Pinned state")
    assert_equal([tab["muted"] for tab in tabs], [tab["muted"] for tab in expected], "Muted state")
    assert_equal(
        [(group["name"], group["color"], group["collapsed"]) for group in groups],
        [("Archived", "#436BD7", True), ("Reading", "#188129", False)],
        "Group names, colors, and collapse state",
    )
    group_ids = {7: groups[0]["id"], 8: groups[1]["id"], None: None}
    assert_equal([tab["group"] for tab in tabs], [group_ids[tab["groupId"]] for tab in expected], "Tab group membership")
    assert_equal([tab["title"] for tab in tabs if tab["pinned"]], [
        "Imported fixture 0", "Imported fixture 1",
    ], "Background tab titles")
    assert_equal(
        [(item["title"], item["folder"]) for key, item in rows.items() if key[0] == 10],
        [("First bookmark", "Fixture folder/Nested")],
        "Nested bookmark and duplicate suppression",
    )
    if any(key[0] == 11 and item["title"] == "Skipped history" for key, item in rows.items()):
        raise SmokeFailure("Deselected history was imported")
    if not any("fixture-extension" in entry for entry in rows[(2, 0, 0)]):
        raise SmokeFailure("The selected extension inventory was not persisted")
    if not checkpoint:
        raise SmokeFailure("The import did not create a rollback checkpoint")


def source_snapshot(path):
    stat = path.stat()
    return (stat.st_dev, stat.st_ino, stat.st_mtime_ns, hashlib.sha256(path.read_bytes()).digest())


def verify_process_logs(paths, private_values):
    markers = [value.encode(encoding) for value in private_values
               for encoding in ("utf-8", "utf-16-le")]
    for path in paths:
        output = path.read_bytes()
        if any(marker in output for marker in markers):
            raise SmokeFailure("Astra process output contained private import data")


def run(exe, out, timeout, observe):
    with disposable_workspace() as workspace, run_server() as server:
        write_to = workspace / "companion-export.json"
        malformed = workspace / "invalid.json"
        data = fixture(server)
        write_to.write_text(json.dumps(data), encoding="utf-8")
        rejected_label = "Synthetic rejected export privacy marker"
        malformed.write_text(f'{{"profileName":{json.dumps(rejected_label)},"version":',
                             encoding="utf-8")
        sources = {path: source_snapshot(path) for path in (write_to, malformed)}
        profile = workspace / "data"
        database = profile / "profiles" / "Default" / "session.sqlite3"
        browser = WizardBrowser(exe, profile, out, server.server_port, timeout)
        try:
            welcome = browser.dialog("Astra setup")
            browser.require_task_text(welcome, SIGN_IN_NOTICE)
            before, no_checkpoint = browser.wait("the baseline profile to save", lambda: read_session(database))
            assert_equal(no_checkpoint, None, "Initial import checkpoint")
            original = migration_preferences(before)
            proposed = {
                "search_engine": data["searchEngine"],
                "home_page": data["homePage"],
                "default_zoom": data["defaultZoomFactor"],
            }
            for name, value in proposed.items():
                if original[name] == value:
                    raise SmokeFailure(f"Fixture must propose a different value for {name}")
            browser.click_task(welcome, CHOOSE_FILE)
            source_dialog = browser.dialog(SOURCE_TITLE)
            browser.click_task(source_dialog, BACK)
            welcome = browser.dialog("Astra setup")
            cancelled, checkpoint = browser.wait("the profile after returning to setup",
                                                lambda: read_session(database))
            assert_equal(cancelled[(0, 0, 0)]["first_run"], True, "Pending first-run setup")
            assert_equal(checkpoint, None, "Cancelled import checkpoint")
            assert_equal(layout(cancelled), layout(before), "Profile after returning to setup")
            browser.click_task(welcome, CHOOSE_FILE)

            browser.choose_export(malformed)
            browser.post(browser.control(browser.dialog("Could not open the export"), IDOK), BM_CLICK)
            unchanged, checkpoint = browser.wait("the original profile after the rejected export",
                                                 lambda: read_session(database))
            assert_equal(checkpoint, None, "Rejected export checkpoint")
            assert_equal(layout(unchanged), layout(before), "Profile after the rejected export")
            assert_equal(migration_preferences(unchanged), original, "Preferences after rejected export")
            browser.choose_export(write_to)
            browser.commit_selection(data, opt_in=True, server=server)
            active_path = f"/imported/{ACTIVE}"
            browser.wait("the selected imported tab to reach the loopback page",
                         lambda: server.counts().get(active_path))
            time.sleep(observe)
            requests = server.counts()
            assert_equal(set(requests), {active_path}, "Loaded imported URLs")
            imported, checkpoint = browser.wait(
                "the imported tabs to reach SQLite",
                lambda: _imported_session(database),
            )
            verify_import(imported, checkpoint, data)
            assert_equal(imported[(0, 0, 0)]["first_run"], False, "Completed first-run setup")
            opted_in = migration_preferences(imported)
            assert_equal(opted_in, proposed, "Opted-in preferences")
            print(f"PASS  Imported {TABS} tabs with only the selected URL fetched", flush=True)

            # Exit the whole app via the native menu. Closing separate windows
            # would intentionally remove them from the next launch's session.
            browser.menu_command("x")
            assert_equal(browser.process.wait(timeout=timeout), 0, "Clean full exit")
            restart_out = out / "restart"
            restart_out.mkdir(exist_ok=True)
            browser = WizardBrowser(exe, profile, restart_out, server.server_port, timeout)
            browser.wait("the imported tab to render on relaunch", lambda: any(
                browser.caption(frame).startswith("Astra import fixture")
                for frame in browser.frames()
            ) and server.counts().get(active_path, 0) > requests[active_path])
            time.sleep(observe)
            restarted = server.counts()
            assert_equal(set(restarted), {active_path}, "Loaded URLs after reopening the import")
            restored, checkpoint = browser.wait(
                "the complete saved import after relaunch", lambda: _imported_session(database)
            )
            verify_import(restored, checkpoint, data)
            after_restart = migration_preferences(restored)
            assert_equal(after_restart, proposed, "Opted-in preferences after restart")
            print(f"PASS  Reopened {TABS} imported tabs with only the selected URL fetched", flush=True)
            print("PASS  Opted-in search engine, home page, and default zoom survived restart", flush=True)
            browser.click_task(browser.open_import_from_menu(), ROLLBACK)
            confirm = browser.dialog("Undo the last import")
            browser.post(browser.control(confirm, IDOK), BM_CLICK)
            reverted, _ = browser.wait("rollback to restore the original layout", lambda: _rolled_back(database, before))
            assert_equal(reverted[(0, 0, 0)]["first_run"], False, "Completed setup after rollback")
            after_rollback = migration_preferences(reverted)
            assert_equal(after_rollback, original, "Preferences after rollback")
            print("PASS  Rollback restored the original layout and preferences and consumed its checkpoint", flush=True)

            # Leave the preferences unchecked, then confirm that bookmarks imported.
            browser.wait("the original browser frame after rollback", lambda: len(browser.frames()) == 1)
            browser.open_import_from_menu()
            browser.choose_export(write_to)
            browser.commit_selection(data, opt_in=False, server=server)
            declined, _ = browser.wait("the second import checkpoint", lambda: _imported_session(database))
            assert_equal([item["title"] for key, item in declined.items() if key[0] == 10],
                         ["First bookmark"], "Bookmark after declining preference changes")
            without_opt_in = migration_preferences(declined)
            assert_equal(without_opt_in, original, "Preferences without explicit opt-in")
            print("PASS  Leaving preferences unchecked preserved them while importing bookmarks", flush=True)
            preferences_by_stage = {
                "before": original,
                "opted_in": opted_in,
                "after_restart": after_restart,
                "after_rollback": after_rollback,
                "without_opt_in": without_opt_in,
            }
            preference_results = {
                name: {stage: preferences[name] for stage, preferences in preferences_by_stage.items()}
                for name in original
            }
            browser.menu_command("x")
            assert_equal(browser.process.wait(timeout=timeout), 0, "Clean final exit")
            for path, expected in sources.items():
                assert_equal(source_snapshot(path), expected, "Original synthetic export file")
            tabs = data["windows"][0]["tabs"]
            verify_process_logs(
                (out / "process.log", restart_out / "process.log"),
                [rejected_label, data["profileName"], data["homePage"], "First bookmark",
                 "Skipped history", "Fixture extension",
                 *(tab[field] for tab in tabs for field in ("title", "url"))],
            )
            return {"tabs": TABS, "requests_by_path": requests, "observation_seconds": observe,
                    "sign_in_disclosure_verified": True, "pre_commit_import_requests": 0,
                    "source_export_files_unchanged": True, "process_output_privacy_checked": True,
                    "restart_requests": {active_path: restarted[active_path] - requests[active_path]},
                    **preference_results,
                    "first_run_back_verified": True, "restart_layout_verified": True,
                    "rollback": True, "malformed_export_recovered": True, "history_deselected": True}
        finally:
            browser.cleanup()


def _imported_session(path):
    session = read_session(path)
    return session if session and session[1] else None


def _rolled_back(path, before):
    state = read_session(path)
    if state and state[1] is None and layout(state[0]) == layout(before):
        return state
    return None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--timeout", type=float, default=35)
    parser.add_argument("--observe-seconds", type=float, default=8)
    args = parser.parse_args()
    if sys.platform != "win32":
        parser.error("This test requires an interactive Windows desktop")
    if not args.exe.is_file():
        parser.error("The specified Astra executable does not exist")
    if args.timeout <= 0 or args.observe_seconds <= 0:
        parser.error("Timeout and observation interval must be positive")
    args.out.mkdir(parents=True, exist_ok=True)
    try:
        result = run(args.exe.resolve(), args.out.resolve(), args.timeout, args.observe_seconds)
    except (OSError, SmokeFailure, subprocess.TimeoutExpired) as error:
        parser.exit(1, f"FAIL  {error}\n")
    with args.exe.open("rb") as exe:
        checksum = hashlib.file_digest(exe, "sha256").hexdigest()
    report = {"executable": str(args.exe.resolve()), "sha256": checksum, **result}
    (args.out / "wizard-result.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
