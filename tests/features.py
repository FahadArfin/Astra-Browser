"""Verify Astra shortcuts in isolated Windows profiles and loopback pages."""

import argparse
import base64
from contextlib import closing, contextmanager
import ctypes
from ctypes import wintypes
import hashlib
import json
from pathlib import Path
import re
import sqlite3
import subprocess
import sys
import tempfile
import time

from msaa_live import client_for
from smoke import (
    Browser,
    Native,
    PW_RENDERFULLCONTENT,
    SmokeFailure,
    VK_CONTROL,
    VK_SHIFT,
    WM_CLOSE,
    WM_GETTEXT,
    bind,
    loopback_fixture,
    win_error,
)
from tabflows import MK_LBUTTON, WM_LBUTTONDOWN, WM_LBUTTONUP


WM_COMMAND = 0x0111
LB_GETCOUNT = 0x018B
LB_GETTEXT = 0x0189
LB_SETCURSEL = 0x0186
LVM_GETITEMCOUNT = 0x1004
LVM_GETCOLUMNWIDTH = 0x101D
LVM_GETHEADER = 0x101F
WORKING_SET_COLUMN = 3
VK_ESCAPE = 0x1B
VK_F11 = 0x7A
VK_ADD = 0x6B
IDOK = 1
GW_OWNER = 4
WAIT_OBJECT_0 = 0
WAIT_TIMEOUT = 258
SYNCHRONIZE = 0x100000
PROCESS_QUERY_LIMITED_INFORMATION = 0x1000
PROCESS_TERMINATE = 0x0001


class ChildProcess:
    """A handle to an already attributed child of the test Astra process."""

    def __init__(self, pid, *, allow_termination=False):
        kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        open_process = bind(
            kernel,
            "OpenProcess",
            wintypes.HANDLE,
            wintypes.DWORD,
            wintypes.BOOL,
            wintypes.DWORD,
        )
        self.wait_one = bind(
            kernel,
            "WaitForSingleObject",
            wintypes.DWORD,
            wintypes.HANDLE,
            wintypes.DWORD,
        )
        self.get_code = bind(
            kernel,
            "GetExitCodeProcess",
            wintypes.BOOL,
            wintypes.HANDLE,
            ctypes.POINTER(wintypes.DWORD),
        )
        self.terminate = bind(
            kernel, "TerminateProcess", wintypes.BOOL, wintypes.HANDLE, wintypes.UINT
        )
        self.close = bind(kernel, "CloseHandle", wintypes.BOOL, wintypes.HANDLE)
        access = SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION
        if allow_termination:
            access |= PROCESS_TERMINATE
        self.handle = open_process(access, False, pid)
        if not self.handle:
            raise win_error("OpenProcess")
        self.pid = pid

    def poll(self):
        status = self.wait_one(self.handle, 0)
        if status == WAIT_TIMEOUT:
            return None
        if status != WAIT_OBJECT_0:
            raise win_error("WaitForSingleObject")
        code = wintypes.DWORD()
        if not self.get_code(self.handle, ctypes.byref(code)):
            raise win_error("GetExitCodeProcess")
        return code.value

    def wait(self, timeout):
        status = self.wait_one(self.handle, round(timeout * 1_000))
        if status == WAIT_TIMEOUT:
            raise subprocess.TimeoutExpired(f"private Astra PID {self.pid}", timeout)
        if status != WAIT_OBJECT_0:
            raise win_error("WaitForSingleObject")
        return self.poll()

    def kill(self):
        if self.poll() is None and not self.terminate(self.handle, 1):
            raise win_error("TerminateProcess")


def windows_arguments(command):
    shell = ctypes.WinDLL("shell32", use_last_error=True)
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    parse = bind(
        shell,
        "CommandLineToArgvW",
        ctypes.POINTER(wintypes.LPWSTR),
        wintypes.LPCWSTR,
        ctypes.POINTER(ctypes.c_int),
    )
    local_free = bind(kernel, "LocalFree", wintypes.HANDLE, wintypes.HANDLE)
    count = ctypes.c_int()
    arguments = parse(command, ctypes.byref(count))
    if not arguments:
        raise win_error("CommandLineToArgvW")
    try:
        return arguments[: count.value]
    finally:
        local_free(arguments)


def powershell(script):
    script = "[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)\n" + script
    encoded = base64.b64encode(script.encode("utf-16le")).decode("ascii")
    result = subprocess.run(
        ["powershell.exe", "-NoProfile", "-NonInteractive", "-EncodedCommand", encoded],
        capture_output=True,
        encoding="utf-8",
        check=True,
        timeout=10,
        creationflags=subprocess.CREATE_NO_WINDOW,
    )
    return result.stdout


class FeatureRun:
    def __init__(self, args, fixture, profile):
        self.args = args
        self.fixture = fixture
        self.profile = profile
        self.native = Native()
        user32 = ctypes.WinDLL("user32", use_last_error=True)
        self.get_window = bind(
            user32, "GetWindow", wintypes.HWND, wintypes.HWND, wintypes.UINT
        )
        self.report = {}
        self.browser = None
        self.frame = None

    @contextmanager
    def session(self, name, *, prepare_profile=None):
        profile = self.profile / name
        profile.mkdir()
        if prepare_profile is not None:
            prepare_profile(profile)
        output = self.args.out / name
        output.mkdir(exist_ok=True)
        self.browser = Browser(
            self.native, self.args.exe, profile, output, restore=False
        )
        try:
            self.frame = self.wait("Astra main frame", self.first_frame)
            before = self.fixture.beacons("one")
            self.browser.navigate(self.frame, self.fixture.url("one"))
            self.wait(
                "loopback WebView2 page", lambda: self.fixture.beacons("one") > before
            )
            self.wait(
                "loopback native title",
                lambda: self.browser.state(self.frame)
                == ("Astra Fixture One \u2014 Astra", self.fixture.url("one")),
            )
            yield output, profile
        finally:
            self.dismiss_dialogs()
            self.browser.cleanup()

    def first_frame(self):
        for frame in self.browser.frames():
            if self.browser.address(frame):
                return frame
        return None

    def wait(self, description, predicate, *, timeout=None):
        deadline = time.monotonic() + (self.args.timeout if timeout is None else timeout)
        last_error = None
        while time.monotonic() < deadline:
            self.browser.ensure_running()
            try:
                if result := predicate():
                    return result
            except (OSError, sqlite3.OperationalError) as error:
                last_error = error
            time.sleep(0.15)
        error = f" Last Win32 or SQLite error: {last_error}." if last_error else ""
        raise SmokeFailure(f"Timed out waiting for {description}.{error}")

    def windows(self, browser=None):
        browser = browser or self.browser
        handles = []

        @self.native.enumerator
        def visit(hwnd, unused):
            if browser.owns(hwnd) and self.native.visible(hwnd):
                handles.append(hwnd)
            return True

        if not self.native.enum_windows(visit, 0):
            raise win_error("EnumWindows")
        return handles

    def title(self, hwnd):
        self.browser.require_owned(hwnd)
        text = ctypes.create_unicode_buffer(512)
        self.native.window_title(hwnd, text, len(text))
        return text.value

    def class_name(self, hwnd):
        self.browser.require_owned(hwnd)
        name = ctypes.create_unicode_buffer(256)
        self.native.class_name(hwnd, name, len(name))
        return name.value

    def dialog(self, name):
        return self.wait(
            repr(name),
            lambda: next(
                (hwnd for hwnd in self.windows() if self.title(hwnd) == name), None
            ),
        )

    def press(self, key, *modifiers):
        # A modal dialog may consume queued key releases in its nested pump.
        # Start the next action with explicit releases on the same owned frame.
        for modifier in (VK_CONTROL, VK_SHIFT, 0x12):
            self.browser.stroke(self.frame, modifier, False)
        self.browser.key(self.frame, key, *modifiers)

    def close_dialog(self, dialog):
        self.browser.post(dialog, WM_CLOSE)
        self.wait("modal dialog to close", lambda: dialog not in self.windows())

    def dismiss_dialogs(self):
        if self.browser.process.poll() is not None:
            return
        for hwnd in self.windows():
            if self.browser.owns(hwnd) and self.class_name(hwnd) == "#32770":
                self.browser.post(hwnd, WM_CLOSE)

    def child(self, window, cls, after=None):
        self.browser.require_owned(window)
        child = self.native.find_child(window, after, cls, None)
        if child:
            self.browser.require_owned(child)
        return child

    def scalar(self, hwnd, message, wparam=0, lparam=0):
        self.browser.require_owned(hwnd)
        result = ctypes.c_size_t()
        if not self.native.send_timeout(
            hwnd, message, wparam, lparam, 0x23, 750, ctypes.byref(result)
        ):
            raise win_error("SendMessageTimeoutW")
        return ctypes.c_ssize_t(result.value).value

    def list_rows(self, dialog):
        control = self.wait("native list box", lambda: self.child(dialog, "ListBox"))
        count = self.scalar(control, LB_GETCOUNT)
        rows = []
        for index in range(count):
            value = ctypes.create_unicode_buffer(4096)
            self.browser.send(control, LB_GETTEXT, index, value)
            rows.append(value.value)
        return control, rows

    def select_row(self, dialog, text):
        control, rows = self.list_rows(dialog)
        matches = [index for index, row in enumerate(rows) if text in row]
        if len(matches) != 1:
            raise SmokeFailure(f"Expected one row containing {text!r}, got {rows!r}")
        self.scalar(control, LB_SETCURSEL, matches[0])
        self.browser.post(dialog, WM_COMMAND, IDOK)
        return rows[matches[0]]

    def store(self, profile, kind):
        db = profile / "profiles" / "Default" / "session.sqlite3"
        if not db.is_file():
            return []
        with closing(
            sqlite3.connect(db.as_uri() + "?mode=ro", uri=True, timeout=0.25)
        ) as conn:
            rows = conn.execute(
                "SELECT payload FROM session_rows WHERE kind = ?", (kind,)
            )
            return [json.loads(payload) for (payload,) in rows]

    def capture(self, hwnd, result):
        capture = self.browser.capture(hwnd, PW_RENDERFULLCONTENT)
        capture.save(result)
        return capture

    def record(self, name, check):
        try:
            evidence = check()
        except (
            OSError,
            SmokeFailure,
            subprocess.SubprocessError,
            sqlite3.Error,
        ) as error:
            self.report[name] = {"status": "failed", "detail": str(error)}
            print(f"FAIL  {name} — {error}", flush=True)
            self.dismiss_dialogs()
        else:
            self.report[name] = {"status": "passed", "detail": evidence}
            print(f"PASS  {name} — {evidence}", flush=True)

    def bookmark(self, profile):
        self.press(ord("D"), VK_CONTROL)
        name_dialog = self.dialog("New bookmark")
        edit = self.wait("bookmark name field", lambda: self.child(name_dialog, "Edit"))
        initial = ctypes.create_unicode_buffer(4096)
        self.browser.send(edit, WM_GETTEXT, len(initial), initial)
        if initial.value != "Astra Fixture One":
            raise SmokeFailure(
                f"Bookmark name field had unexpected value {initial.value!r}"
            )
        self.browser.post(name_dialog, WM_COMMAND, IDOK)
        folder = self.dialog("Save bookmark to")
        self.select_row(folder, "Bookmarks")
        url = self.fixture.url("one")
        self.wait(
            "bookmark committed to disposable profile",
            lambda: any(row["url"] == url for row in self.store(profile, 10)),
        )
        return "Accepted the prefilled page title and saved the fixture in Bookmarks"

    def library(self, title, key, modifiers, output):
        self.press(key, *modifiers)
        dialog = self.dialog(title)
        _, rows = self.list_rows(dialog)
        self.capture(dialog, output)
        self.close_dialog(dialog)
        if not any(self.fixture.url("one") in row for row in rows):
            raise SmokeFailure(f"Fixture URL was missing from {title}: {rows!r}")
        return f"{title} displayed the fixture URL in its native list"

    def task_manager_working_set_order(self, processes):
        header = self.scalar(processes, LVM_GETHEADER)
        if not header:
            raise SmokeFailure("Task Manager process list has no column header")
        self.browser.require_owned(header)
        bounds = wintypes.RECT()
        if not self.native.window_rect(header, ctypes.byref(bounds)):
            raise win_error("GetWindowRect(Task Manager column header)")
        widths = [
            self.scalar(processes, LVM_GETCOLUMNWIDTH, index)
            for index in range(WORKING_SET_COLUMN + 1)
        ]
        x = sum(widths[:-1]) + widths[-1] // 2
        y = (bounds.bottom - bounds.top) // 2
        if min(widths) <= 0 or not 0 < x < bounds.right - bounds.left or y <= 0:
            raise SmokeFailure("Task Manager Working set header has unusable bounds")
        point = (y << 16) | x

        with client_for(self, processes) as accessible:
            def sample():
                count = self.scalar(processes, LVM_GETITEMCOUNT)
                if not 2 <= count <= 256:
                    return ()
                descriptions = [
                    accessible.string(12, "accDescription", index)
                    for index in range(1, count + 1)
                ]
                if self.scalar(processes, LVM_GETITEMCOUNT) != count:
                    return ()
                values = []
                for description in descriptions:
                    cell = re.search(
                        r"(?:^|, )Working set: ([0-9]+\.[0-9]|—)(?:, |$)", description
                    )
                    if cell is None:
                        raise SmokeFailure(f"Missing Working set cell in {description!r}")
                    values.append(None if cell[1] == "—" else float(cell[1]))
                return tuple(values)

            def ordered(descending):
                observed = sample()
                # A periodic refresh can replace cells during the MSAA reads.
                if not observed or observed != sample():
                    return None
                available = tuple(value for value in observed if value is not None)
                if len(set(available)) < 2:
                    return None
                expected = tuple(sorted(available, reverse=descending))
                expected += (None,) * (len(observed) - len(available))
                return observed if observed == expected else None

            orders = {}
            for direction, descending in (("descending", True), ("ascending", False)):
                self.scalar(header, WM_LBUTTONDOWN, MK_LBUTTON, point)
                self.scalar(header, WM_LBUTTONUP, 0, point)
                orders[direction] = self.wait(
                    f"Working set header to sort process RAM {direction}",
                    lambda descending=descending: ordered(descending),
                )
        return orders

    def task_manager_activity_age(self, tabs):
        with client_for(self, tabs) as accessible:
            if self.scalar(tabs, LVM_GETITEMCOUNT) != 1:
                raise SmokeFailure("Expected one loopback fixture in Task Manager")
            if accessible.name(1) != "Astra Fixture One":
                raise SmokeFailure("Task Manager did not show the loopback fixture")

            def age():
                details = accessible.string(12, "accDescription", 1)
                cell = re.search(r"(?:^|, )Last activity: (Now|[0-9]+ s)(?:, |$)", details)
                if cell is None:
                    raise SmokeFailure(f"Missing Last activity reading in {details!r}")
                return 0 if cell[1] == "Now" else int(cell[1].split()[0])

            before = age()

            def advanced():
                current = age()
                return current if current > before else None

            after = self.wait("the visible Last activity age to advance", advanced)
        return before, after

    def task_manager(self, output, *, check_activity=False):
        self.press(VK_ESCAPE, VK_SHIFT)
        dialog = self.dialog("Browser Task Manager")
        processes = self.wait(
            "process list view", lambda: self.child(dialog, "SysListView32")
        )
        tabs = self.wait(
            "tab list view", lambda: self.child(dialog, "SysListView32", processes)
        )
        process_count = self.wait(
            "live task manager rows", lambda: self.scalar(processes, LVM_GETITEMCOUNT)
        )
        tab_count = self.scalar(tabs, LVM_GETITEMCOUNT)
        # A second sample fills CPU and asynchronous GPU and process role data.
        time.sleep(2.35)
        working_sets = self.task_manager_working_set_order(processes)
        activity = self.task_manager_activity_age(tabs) if check_activity else None
        if output is not None:
            self.capture(dialog, output)
        self.close_dialog(dialog)
        if process_count < 1 or tab_count < 1:
            raise SmokeFailure(
                f"Task manager has {process_count} process rows, {tab_count} tab rows"
            )
        evidence = (
            f"Live dialog showed {process_count} process rows and {tab_count} tab rows. "
            f"Native header clicks sorted Working set (MiB) descending "
            f"{working_sets['descending']} and ascending {working_sets['ascending']}."
        )
        if activity is not None:
            evidence += f" Last activity advanced from {activity[0]} s to {activity[1]} s while open."
        return evidence

    def zoom(self, profile, output):
        origin = self.fixture.url("one").rsplit("/smoke/", 1)[0]

        def stored_zoom(expected):
            settings = self.store(profile, 0)
            return (
                settings and abs(settings[0]["zoom"].get(origin, 1) - expected) < 0.001
            )

        baseline = self.capture(self.frame, output / "zoom-100.png")
        self.press(VK_ADD, VK_CONTROL)
        self.wait("persisted 110% WebView2 zoom", lambda: stored_zoom(1.1))
        enlarged = self.capture(self.frame, output / "zoom-110.png")
        self.press(ord("0"), VK_CONTROL)
        self.wait("persisted reset to 100% zoom", lambda: stored_zoom(1.0))
        reset = self.capture(self.frame, output / "zoom-reset.png")
        if (baseline.width, baseline.height) != (enlarged.width, enlarged.height):
            raise SmokeFailure("Frame dimensions changed during page zoom")
        if (baseline.width, baseline.height) != (reset.width, reset.height):
            raise SmokeFailure("Frame dimensions changed during page zoom reset")
        stride = baseline.width * 4
        content_offset = baseline.height // 3 * stride
        content_before = baseline.pixels[content_offset:]
        content_larger = enlarged.pixels[content_offset:]
        content_after = reset.pixels[content_offset:]
        changed = sum(
            first != second for first, second in zip(content_before, content_larger)
        )
        remaining = sum(
            first != second for first, second in zip(content_before, content_after)
        )
        if changed < 1_000 or remaining >= changed // 3:
            raise SmokeFailure(
                f"Page pixels changed by {changed} bytes and reset difference was {remaining}"
            )
        return "Site zoom persisted 110%, changed page pixels, then reset to the original rendering"

    def fullscreen(self, output):
        edit = self.browser.address(self.frame)
        self.browser.require_owned(edit)
        prior = wintypes.RECT()
        if not self.native.window_rect(self.frame, ctypes.byref(prior)):
            raise win_error("GetWindowRect")
        self.press(VK_F11)
        self.wait(
            "fullscreen hides the address edit", lambda: not self.native.visible(edit)
        )
        self.capture(self.frame, output)
        self.press(VK_F11)
        self.wait(
            "return of the native address edit", lambda: self.native.visible(edit)
        )
        restored = wintypes.RECT()
        if not self.native.window_rect(self.frame, ctypes.byref(restored)):
            raise win_error("GetWindowRect")
        if bytes(prior) != bytes(restored):
            raise SmokeFailure("Exiting fullscreen did not restore the frame bounds")
        return "F11 hid native chrome and restored its prior window bounds on exit"

    def child_processes(self):
        parent = self.browser.process.pid
        raw = powershell(f"""
$all = @(Get-CimInstance Win32_Process -Filter 'ParentProcessId = {parent}')
ConvertTo-Json -Compress -InputObject @($all | Select-Object ProcessId, ExecutablePath, CommandLine)
""")
        return json.loads(raw)

    def private_child(self, profile):
        for child in self.child_processes():
            if (
                not child["ExecutablePath"]
                or Path(child["ExecutablePath"]) != self.args.exe
            ):
                continue
            argv = windows_arguments(child["CommandLine"])
            if "--private" in argv and "--data-dir" in argv:
                data_dir = Path(argv[argv.index("--data-dir") + 1])
                if data_dir == profile:
                    return child["ProcessId"]
        return None

    def private_window(self, profile, output):
        self.press(ord("N"), VK_CONTROL, VK_SHIFT)
        pid = self.wait(
            "private Astra child using this test's data root",
            lambda: self.private_child(profile),
        )
        child = object.__new__(Browser)
        child.native = self.native
        child.process = ChildProcess(pid, allow_termination=True)
        try:
            frame = self.wait(
                "private window", lambda: next(iter(child.frames()), None)
            )
            self.wait(
                "private start-page caption",
                lambda: child.state(frame) == ("New tab \u2014 Astra Private", ""),
            )
            capture = child.capture(frame, PW_RENDERFULLCONTENT)
            capture.save(output)
            before = self.fixture.beacons("two")
            child.navigate(frame, self.fixture.url("two"))
            self.wait(
                "private loopback page", lambda: self.fixture.beacons("two") > before
            )
            self.wait(
                "private page caption",
                lambda: child.state(frame)
                == ("Astra Fixture Two \u2014 Astra Private", self.fixture.url("two")),
            )
        finally:
            try:
                child.cleanup()
                exit_code = child.process.poll()
            finally:
                child.process.close(child.process.handle)
        if exit_code != 0:
            raise SmokeFailure("Private process did not close cleanly")
        if any((profile / "private").iterdir()):
            raise SmokeFailure(
                "The private process left its owned session folder behind"
            )
        if any(
            row["url"] == self.fixture.url("two") for row in self.store(profile, 11)
        ):
            raise SmokeFailure(
                "Private browsing URL leaked to the regular profile's history"
            )
        return "Unique child profile rendered a private page, exited cleanly, and removed its session folder"

    def webview_child(self, profile):
        for child in self.child_processes():
            image = child["ExecutablePath"]
            if not image or Path(image).name.casefold() != "msedgewebview2.exe":
                continue
            for option in windows_arguments(child["CommandLine"]):
                flag, _, value = option.partition("=")
                if flag == "--user-data-dir" and Path(value).is_absolute():
                    if Path(value).resolve().is_relative_to(profile):
                        return child["ProcessId"]
        return None

    def accessibility(self, browser, hwnd):
        browser.require_owned(hwnd)
        script = f"""
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$root = [System.Windows.Automation.AutomationElement]::FromHandle([IntPtr]{hwnd})
$walker = [System.Windows.Automation.TreeWalker]::ControlViewWalker
$pending = [Collections.Generic.Queue[object]]::new()
$pending.Enqueue($root)
$rows = [Collections.Generic.List[object]]::new()
while ($pending.Count -and $rows.Count -lt 250) {{
    $next = $pending.Dequeue()
    $rows.Add(@{{ name=$next.Current.Name; type=$next.Current.ControlType.ProgrammaticName }})
    $child = $walker.GetFirstChild($next)
    while ($child -and $pending.Count -lt 250) {{
        $pending.Enqueue($child)
        $child = $walker.GetNextSibling($child)
    }}
}}
ConvertTo-Json -Compress -InputObject @($rows.ToArray())
"""
        return json.loads(powershell(script))

    def overlay(self, name, key, expected, *, popup):
        with self.session(name) as (output, profile):
            browser = self.browser
            target = self.frame
            try:
                if popup:
                    pid = self.wait(
                        "WebView2 child for the disposable profile",
                        lambda: self.webview_child(profile),
                    )
                    browser = object.__new__(Browser)
                    browser.native = self.native
                    browser.process = ChildProcess(pid)
                    related = {
                        hwnd
                        for hwnd in self.windows(browser)
                        if self.get_window(hwnd, GW_OWNER) == self.frame
                    }
                    self.press(key, VK_CONTROL)
                    target = self.wait(
                        f"owned {name} WebView2 popup",
                        lambda: next(
                            (
                                hwnd
                                for hwnd in self.windows(browser)
                                if hwnd not in related
                                and self.get_window(hwnd, GW_OWNER) == self.frame
                            ),
                            None,
                        ),
                    )
                else:
                    self.press(key, VK_CONTROL)

                def expected_controls():
                    rows = self.accessibility(browser, target)
                    return [
                        row
                        for row in rows
                        if row["name"] and row["name"].casefold() in expected
                    ]

                found = self.wait(f"{name} accessibility controls", expected_controls)
                if popup:
                    browser.capture(target, PW_RENDERFULLCONTENT).save(
                        output / f"{name}.png"
                    )
            finally:
                if browser is not self.browser and hasattr(browser, "process"):
                    browser.process.close(browser.process.handle)

            # Retain matching controls only. Print previews also expose the
            # host's configured printer names through their dropdown list.
            (output / "ui-evidence.json").write_text(
                json.dumps(found, indent=2), encoding="utf-8"
            )
            labels = sorted({row["name"] for row in found})
            evidence = f"Owned WebView exposed {', '.join(labels)}"
            if name == "print":
                evidence += ". Preview only. No print submitted"
            return evidence

    def run_task_manager(self):
        with self.session("native"):
            self.record(
                "Shift+Escape task manager",
                lambda: self.task_manager(None, check_activity=True),
            )

    def run(self):
        with self.session("native") as (output, profile):
            self.record("Ctrl+D bookmark", lambda: self.bookmark(profile))
            self.record(
                "Ctrl+Shift+O bookmarks",
                lambda: self.library(
                    "Bookmarks",
                    ord("O"),
                    (VK_CONTROL, VK_SHIFT),
                    output / "bookmarks.png",
                ),
            )
            self.record(
                "Ctrl+H history",
                lambda: self.library(
                    "Recently visited pages",
                    ord("H"),
                    (VK_CONTROL,),
                    output / "history.png",
                ),
            )
            self.record(
                "Shift+Escape task manager",
                lambda: self.task_manager(output / "task-manager.png"),
            )
            self.record("Ctrl+Num+ and Ctrl+0 zoom", lambda: self.zoom(profile, output))
            self.record(
                "F11 fullscreen", lambda: self.fullscreen(output / "fullscreen.png")
            )
            self.record(
                "Ctrl+Shift+N private",
                lambda: self.private_window(profile, output / "private.png"),
            )
        self.record(
            "Ctrl+F find",
            lambda: self.overlay(
                "find",
                ord("F"),
                (
                    "find",
                    "find on page",
                    "find in page",
                    "next match",
                    "previous match",
                ),
                popup=True,
            ),
        )
        self.record(
            "Ctrl+J downloads",
            lambda: self.overlay("downloads", ord("J"), ("downloads",), popup=True),
        )
        self.record(
            "Ctrl+P print preview",
            lambda: self.overlay(
                "print", ord("P"), ("print", "destination"), popup=False
            ),
        )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=Path("out/features"))
    parser.add_argument("--timeout", type=float, default=12)
    parser.add_argument("--task-manager-only", action="store_true")
    args = parser.parse_args()
    if sys.platform != "win32":
        parser.error("the Astra Win32 feature suite requires Windows")
    if not 0 < args.timeout < float("inf"):
        parser.error("--timeout must be a finite positive number")
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    if not args.exe.is_file():
        parser.error(f"Astra executable does not exist at {args.exe}")
    args.out.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(
        prefix="astra-feature-", ignore_cleanup_errors=True
    ) as root:
        with loopback_fixture() as fixture:
            test = FeatureRun(args, fixture, Path(root).resolve())
            if args.task_manager_only:
                test.run_task_manager()
            else:
                test.run()
    result = {
        "executable": str(args.exe),
        "sha256": hashlib.sha256(args.exe.read_bytes()).hexdigest(),
        "checks": test.report,
    }
    (args.out / "results.json").write_text(
        json.dumps(result, indent=2) + "\n", encoding="utf-8"
    )
    return int(any(check["status"] == "failed" for check in test.report.values()))


if __name__ == "__main__":
    sys.exit(main())
