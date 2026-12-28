"""Verify tab order, pins, groups, workspaces and lazy loading across Astra restart."""

import argparse
from collections import Counter
from contextlib import closing
import ctypes
from ctypes import wintypes
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import sqlite3
from threading import Lock, Thread
import time

from msaa_live import click_main_menu
from quick_sleep import TaskRows
from reclaim_guards import runner, task_rows
from tab_memory import cells
from tabflows import mouse_coordinates, tab_slots


READING_ONE, PINNED, READING_TWO, PROJECT = (
    "/reading-one",
    "/pinned",
    "/reading-two",
    "/project",
)
SEED_ORDER = (READING_ONE, PINNED, READING_TWO, PROJECT)
SAVED_ORDER = (PINNED, READING_ONE, READING_TWO, PROJECT)
GROUP = "Reading list"
WORKSPACE = "Project room"
TIMEOUT = 5
CTRL = 0x11
WM_CLOSE, WM_SETTEXT, WM_GETTEXT = 0x0010, 0x000C, 0x000D
WM_CHAR, WM_CONTEXTMENU, WM_COMMAND = 0x0102, 0x007B, 0x0111
WM_LBUTTONDOWN, WM_LBUTTONUP = 0x0201, 0x0202
LB_GETCOUNT, LB_GETTEXT, LB_GETTEXTLEN, LB_SETCURSEL = 0x018B, 0x0189, 0x018A, 0x0186
IDOK = 1


def page_title(phase, path):
    return f"Astra session layout {phase} {path}"


class Fixture(ThreadingHTTPServer):
    def __init__(self):
        super().__init__(("127.0.0.1", 0), Page)
        self.lock = Lock()
        self.phase = "seed"
        self.requests = {"seed": [], "restore": []}

    def url(self, path):
        return f"http://127.0.0.1:{self.server_port}{path}"

    def record(self, path):
        with self.lock:
            self.requests[self.phase].append(path)
            return self.phase

    def start_restore(self):
        with self.lock:
            self.phase = "restore"

    def snapshot(self):
        with self.lock:
            return {phase: list(paths) for phase, paths in self.requests.items()}


class Page(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_GET(self):
        if self.path not in SEED_ORDER:
            self.send_error(404)
            return
        label = page_title(self.server.record(self.path), self.path)
        body = (
            f'<!doctype html><link rel="icon" href="data:,">'
            f"<title>{label}</title><h1>{label}</h1>"
        ).encode("utf-8")
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        try:
            self.wfile.write(body)
        except (BrokenPipeError, ConnectionResetError):
            # A canceled navigation still counts as a fixture request.
            pass


def read_layout(profile):
    database = profile / "profiles" / "Default" / "session.sqlite3"
    with closing(sqlite3.connect(database.as_uri() + "?mode=ro", uri=True)) as conn:
        dirty = conn.execute("SELECT dirty FROM run_state WHERE id = 1").fetchone()
        rows = conn.execute(
            "SELECT kind, owner, position, payload FROM session_rows "
            "WHERE kind IN (3, 4, 5) ORDER BY kind, owner, position"
        ).fetchall()
    if dirty != (0,):
        raise RuntimeError(
            f"Expected a clean Astra shutdown, found run state {dirty!r}"
        )

    def items(kind, fields):
        selected = [
            (owner, position, json.loads(value))
            for k, owner, position, value in rows
            if k == kind
        ]
        if any(
            (owner, position) != (0, index)
            for index, (owner, position, _) in enumerate(selected)
        ):
            raise RuntimeError(
                f"Expected contiguous session rows for kind {kind}: {selected!r}"
            )
        return [{field: value[field] for field in fields} for _, _, value in selected]

    headers = items(3, ("id", "active", "workspace"))
    if len(headers) != 1:
        raise RuntimeError(f"Expected exactly one saved Astra window: {headers!r}")
    return {
        "dirty": False,
        "window": headers[0],
        "tabs": items(4, ("id", "url", "pinned", "group", "workspace")),
        "groups": items(5, ("id", "name", "color", "collapsed")),
    }


class SessionWindow:
    def __init__(self, job, fixture, phase, evidence):
        self.job = job
        self.api = job.api
        self.fixture = fixture
        self.phase = phase
        self.evidence = evidence
        self.deadline = job.started + TIMEOUT
        self.frame = self.expect(
            "an owned Astra window", lambda: job.main_window("Astra")
        )
        evidence.update(pid=job.process.pid, actions=[])

    def expect(self, description, condition):
        value = runner.wait_for(condition, self.deadline - time.perf_counter(), 0.02)
        if not value:
            title = self.job.owned_title(self.frame) if hasattr(self, "frame") else ""
            raise RuntimeError(f"Expected {description}. Window title: {title!r}")
        return value

    def post(self, window, message, wparam=0, lparam=0):
        if not self.job.post_owned(window, message, wparam, lparam):
            raise RuntimeError(
                f"Could not post message {message:#x} to an owned window"
            )

    def require_owned(self, window):
        if self.api.pid(window) != self.job.process.pid or self.job.process.pid not in self.job.pids():
            raise RuntimeError("The window does not belong to disposable Astra")

    def send(self, window, message, wparam=0, lparam=0):
        value = ctypes.c_size_t()
        if self.api.pid(window) != self.job.process.pid or not self.api.send(
            window, message, wparam, lparam, 0x23, 500, ctypes.byref(value)
        ):
            raise RuntimeError(
                f"Could not send message {message:#x} to an owned control"
            )
        return ctypes.c_ssize_t(value.value).value

    def text(self, control):
        value = ctypes.create_unicode_buffer(512)
        self.send(control, WM_GETTEXT, len(value), ctypes.addressof(value))
        return value.value

    def at(self, path, action, *, requests=None):
        title = page_title(self.phase, path) + " \u2014 Astra"
        self.expect(
            f"selected page {path}", lambda: self.job.owned_title(self.frame) == title
        )
        address = self.job.astra_address(self.frame)
        url = self.fixture.url(path)
        self.expect(f"native address {url}", lambda: self.text(address) == url)
        observed = self.fixture.snapshot()[self.phase]
        self.evidence["actions"].append(
            {
                "action": action,
                "title": title,
                "url": url,
                "requests": observed,
            }
        )
        if requests is not None and observed != requests:
            raise RuntimeError(
                f"Expected requests {requests!r} after {action}, observed {observed!r}"
            )

    def select(self, slot, path, *, requests=None):
        self.job.key(self.frame, ord(str(slot)), (CTRL,))
        self.at(path, f"Ctrl+{slot}", requests=requests)

    def window(self, cls, title=None, *, exclude=None):
        found = []

        @self.api.callback
        def visit(window, _):
            if (
                window != exclude
                and self.api.pid(window) == self.job.process.pid
                and self.api.visible(window)
                and self.api.class_name(window) == cls
                and (
                    title is None
                    or (
                        self.api.get_window(window, 4) == self.frame
                        and self.api.title(window) == title
                    )
                )
            ):
                found.append(window)
            return True

        if not self.api.enum_windows(visit, 0):
            raise ctypes.WinError(ctypes.get_last_error())
        return found[0] if len(found) == 1 else None

    def control(self, dialog, cls, control_id):
        handle = self.api.find_child(dialog, None, cls, None)
        if not handle or self.api.control_id(handle) != control_id:
            raise RuntimeError(f"Could not find native control {control_id} ({cls})")
        return handle

    def dialog(self, title):
        return self.expect(title, lambda: self.window("#32770", title))

    def choose(self, title, label):
        dialog = self.dialog(title)
        control = self.control(dialog, "ListBox", 102)
        count = self.send(control, LB_GETCOUNT)
        if not 1 <= count <= 8:
            raise RuntimeError(f"Unexpected option count in {title!r}: {count}")
        rows = []
        for index in range(count):
            length = self.send(control, LB_GETTEXTLEN, index)
            if not 0 < length <= 512:
                raise RuntimeError(f"Unexpected option length in {title!r}: {length}")
            value = ctypes.create_unicode_buffer(length + 1)
            if self.send(control, LB_GETTEXT, index, ctypes.addressof(value)) < 0:
                raise RuntimeError(f"Could not read option {index} in {title!r}")
            rows.append(value.value)
        self.evidence["actions"].append(
            {"dialog": title, "options": rows, "choose": label}
        )
        if rows.count(label) != 1:
            raise RuntimeError(f"Expected one {label!r} in {title!r}: {rows!r}")
        index = rows.index(label)
        if self.send(control, LB_SETCURSEL, index) != index:
            raise RuntimeError(f"Could not select {label!r} in {title!r}")
        self.post(dialog, WM_COMMAND, IDOK)
        self.expect(f"{title} to close", lambda: not self.window("#32770", title))

    def name(self, title, name):
        dialog = self.dialog(title)
        edit = self.control(dialog, "Edit", 100)
        value = ctypes.create_unicode_buffer(name)
        if not self.send(edit, WM_SETTEXT, 0, ctypes.addressof(value)):
            raise RuntimeError(f"Could not set the name in {title!r}")
        self.post(dialog, WM_COMMAND, IDOK)
        self.expect(f"{title} to close", lambda: not self.window("#32770", title))

    def client_geometry(self):
        user = ctypes.WinDLL("user32", use_last_error=True)
        hwnd, rect = wintypes.HWND, wintypes.RECT
        get_rect = runner.define(user, "GetClientRect", [hwnd, ctypes.POINTER(rect)])
        get_dpi = runner.define(user, "GetDpiForWindow", [hwnd], wintypes.UINT)
        bounds = rect()
        dpi = get_dpi(self.frame)
        if not dpi or not get_rect(self.frame, ctypes.byref(bounds)):
            raise ctypes.WinError(ctypes.get_last_error())
        return bounds.right, dpi

    def pin_second(self):
        # The seed profile still has four unpinned tabs in the default strip.
        client_width, dpi = self.client_geometry()
        user = ctypes.WinDLL("user32", use_last_error=True)
        point = wintypes.POINT
        to_screen = runner.define(
            user, "ClientToScreen", [wintypes.HWND, ctypes.POINTER(point)]
        )
        left, width, y = tab_slots(client_width, dpi, len(SEED_ORDER))[1]
        target = point(left + width // 2, y)
        if not to_screen(self.frame, ctypes.byref(target)):
            raise ctypes.WinError(ctypes.get_last_error())
        # Pass the hit point in a message to this frame. The system pointer stays put.
        self.post(
            self.frame,
            WM_CONTEXTMENU,
            self.frame,
            mouse_coordinates((target.x, target.y)),
        )
        menu = self.expect("the tab context menu", lambda: self.window("#32768"))
        self.post(menu, WM_CHAR, ord("p"), 1)  # &Pin tab
        self.expect("the tab context menu to close", lambda: not self.window("#32768"))

    def tabs_menu(self):
        click_main_menu(self, self.frame)
        main = self.expect("the main menu", lambda: self.window("#32768"))
        self.post(main, WM_CHAR, ord("t"), 1)  # &Tabs and workspaces
        return self.expect(
            "the Tabs and workspaces submenu",
            lambda: self.window("#32768", exclude=main),
        )

    def add_group(self, existing=False):
        self.post(self.tabs_menu(), WM_CHAR, ord("g"), 1)  # Add tab to a &group
        self.choose("Tab group", GROUP if existing else "Create a group…")
        if not existing:
            self.name("New tab group", GROUP)

    def workspace_menu(self):
        width, dpi = self.client_geometry()

        def pixels(dip):
            return (dip * dpi + 48) // 96

        # The default horizontal strip places Workspaces after the layout toggle.
        # This point is inside both its icon-only and named forms.
        if width - 3 * pixels(46) - pixels(4) < pixels(500):
            raise RuntimeError("The owned window is too narrow to show Workspaces")
        point = mouse_coordinates((pixels(57), pixels(22)))
        self.post(self.frame, WM_LBUTTONDOWN, 1, point)
        self.post(self.frame, WM_LBUTTONUP, 0, point)

    def move_to_workspace(self):
        self.workspace_menu()
        self.choose("Workspaces", "Move this tab to a workspace")
        self.choose("Move tab to workspace", "Create a workspace…")
        self.name("New workspace", WORKSPACE)

    def switch_workspace(self, label):
        self.workspace_menu()
        self.choose("Workspaces", "Switch or create a workspace")
        self.choose("Open workspace", label)

    def check_group(self):
        self.post(self.tabs_menu(), WM_CHAR, ord("b"), 1)  # &Bookmark tab group
        dialog = self.dialog("Bookmark tab group")
        edit = self.control(dialog, "Edit", 100)
        name = self.text(edit)
        self.evidence["actions"].append({"active_group_name": name})
        if name != GROUP:
            raise RuntimeError(f"The restored active tab reported group name {name!r}")
        self.post(dialog, WM_CLOSE)
        self.expect(
            "the group naming dialog to close",
            lambda: not self.window("#32770", "Bookmark tab group"),
        )

    def close(self):
        if not self.job.graceful_exit(
            "Astra", max(0, self.deadline - time.perf_counter())
        ):
            raise RuntimeError(
                f"The {self.phase} job did not exit after closing its Astra window"
            )
        kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        exit_code = runner.define(
            kernel,
            "GetExitCodeProcess",
            [wintypes.HANDLE, ctypes.POINTER(wintypes.DWORD)],
        )
        status = wintypes.DWORD()
        if not exit_code(self.job.process.process, ctypes.byref(status)):
            raise ctypes.WinError(ctypes.get_last_error())
        self.evidence["exit_code"] = status.value
        if status.value != 0:
            raise RuntimeError(
                f"The {self.phase} Astra process exited with status {status.value}"
            )


def assert_seed(layout, fixture):
    groups = layout["groups"]
    tabs = layout["tabs"]
    if len(groups) != 1 or groups[0]["name"] != GROUP or groups[0]["collapsed"]:
        raise RuntimeError(f"Expected an expanded {GROUP!r} group: {groups!r}")
    group_id = groups[0]["id"]
    expected = [
        (fixture.url(PINNED), True, None, ""),
        (fixture.url(READING_ONE), False, group_id, ""),
        (fixture.url(READING_TWO), False, group_id, ""),
        (fixture.url(PROJECT), False, None, WORKSPACE),
    ]
    actual = [
        (tab["url"], tab["pinned"], tab["group"], tab["workspace"]) for tab in tabs
    ]
    if actual != expected or len({tab["id"] for tab in tabs}) != len(SAVED_ORDER):
        raise RuntimeError(f"The seed layout did not match {expected!r}: {actual!r}")
    window = layout["window"]
    if window["active"] != tabs[1]["id"] or window["workspace"] != "":
        raise RuntimeError(
            f"Expected the first reading tab to be active in Default: {window!r}"
        )


def exercise(browser, profile, fixture, reader, evidence):
    api = runner.Windows()
    urls = [fixture.url(path) for path in SEED_ORDER]
    seed_argv, seed_env = runner.browser_command(browser, profile, urls, "fresh")
    with runner.Job(api, seed_argv, seed_env) as seed_job:
        seed = SessionWindow(seed_job, fixture, "seed", evidence.setdefault("seed", {}))
        seed.at(READING_ONE, "launch with fixture URLs")
        seed.expect(
            "all seed documents to load",
            lambda: Counter(fixture.snapshot()["seed"]) == Counter(SEED_ORDER),
        )
        seed.pin_second()
        seed.select(1, PINNED)
        seed.select(2, READING_ONE)
        seed.add_group()
        seed.select(3, READING_TWO)
        seed.add_group(existing=True)
        seed.select(4, PROJECT)
        seed.move_to_workspace()
        seed.switch_workspace("Default")
        seed.at(PINNED, "switch back to Default")
        seed.select(2, READING_ONE)
        seed.close()
    layout = read_layout(profile)
    evidence["seed"]["layout"] = layout
    assert_seed(layout, fixture)
    if Counter(fixture.snapshot()["seed"]) != Counter(SEED_ORDER):
        raise RuntimeError("Expected exactly one request for each seed document")

    fixture.start_restore()
    restore_argv, restore_env = runner.browser_command(browser, profile, (), "restore")
    with runner.Job(api, restore_argv, restore_env) as restore_job:
        restored = SessionWindow(
            restore_job, fixture, "restore", evidence.setdefault("restore", {})
        )
        restored.at(
            READING_ONE, "relaunch without command-line URLs", requests=[READING_ONE]
        )
        rows = task_rows(restore_job, restored.frame, reader, restored.expect)
        evidence["restore"]["startup_task_rows"] = rows
        activities = [(tab["Address"], tab["Activity"]) for tab in map(cells, rows)]
        expected_activities = [
            (fixture.url(path), "Foreground" if path == READING_ONE else "Unloaded")
            for path in SAVED_ORDER
        ]
        if activities != expected_activities:
            raise RuntimeError(
                f"Expected restored Task Manager rows {expected_activities!r}: {activities!r}"
            )
        restored.check_group()
        startup = fixture.snapshot()["restore"]
        evidence["restore"]["requests_before_selecting_inactive_tab"] = startup
        if startup != [READING_ONE]:
            raise RuntimeError(
                f"Only the selected tab should request its URL on restore: {startup!r}"
            )

        restored.select(3, READING_TWO, requests=[READING_ONE, READING_TWO])
        restored.check_group()
        workspace_requests = [READING_ONE, READING_TWO, PROJECT]
        restored.switch_workspace(WORKSPACE)
        restored.at(PROJECT, f"switch to {WORKSPACE}", requests=workspace_requests)
        restored.switch_workspace("Default")
        restored.at(READING_TWO, "resume the last selected Default tab", requests=workspace_requests)
        expected_requests = [*workspace_requests, PINNED]
        restored.select(1, PINNED, requests=expected_requests)
        restored.select(2, READING_ONE, requests=expected_requests)
        restored.close()
    final = read_layout(profile)
    evidence["restore"]["layout"] = final
    if final != layout:
        raise RuntimeError(
            "The post-restore save changed the window, order, pins, groups or workspaces"
        )
    if fixture.snapshot()["restore"] != expected_requests:
        raise RuntimeError(
            f"Expected restore requests in selection order: {expected_requests!r}"
        )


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
                with TaskRows() as reader:
                    exercise(browser, profile, fixture, reader, report["evidence"])
            finally:
                fixture.shutdown()
                worker.join()
                report["evidence"]["requests"] = fixture.snapshot()
    finally:
        report["profile_removed"] = runner.remove_profile(profile)
    if not report["profile_removed"]:
        raise RuntimeError(f"Could not remove the disposable profile {profile}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=Path("out/session-layout"))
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
    print(f"Session layout restoration passed in {report['seconds']:.2f}s")


if __name__ == "__main__":
    main()
