"""Check F12 and the Developer tools menu against a loopback tab on an isolated desktop."""

import argparse
import ctypes
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import time

from isolated_checks import check_desktop
from smoke import Browser, SmokeFailure, WM_CLOSE, win_error
from msaa_live import click_main_menu
from tabflows import WM_CHAR, fixture_title, loopback_tabs
from wheel_live import IsolatedWheel, close, wait


VK_F12 = 0x7B
MENU_CLASS = "#32768"


class DeveloperTools:
    def __init__(self, browser, isolated, fixture):
        self.browser = browser
        self.native = browser.native
        self.isolated = isolated
        self.fixture = fixture
        self.url = fixture.url(1)
        self.deadline = time.monotonic() + 16
        self.frame = None
        self.webview_pid = None

    def wait(self, description, condition):
        return wait(self.browser, self.deadline, description, condition)

    def windows(self, pid):
        matches = {}

        @self.native.enumerator
        def visit(hwnd, _):
            if self.native.pid(hwnd) == pid and self.native.visible(hwnd):
                cls = ctypes.create_unicode_buffer(256)
                title = ctypes.create_unicode_buffer(1024)
                if self.native.class_name(hwnd, cls, len(cls)):
                    self.native.window_title(hwnd, title, len(title))
                    matches[hwnd] = (cls.value, title.value)
            return True

        if not self.native.enum_windows(visit, 0):
            raise win_error("EnumDesktopWindows")
        return matches

    def popup(self, exclude=None):
        matches = [
            hwnd for hwnd, (cls, _) in self.windows(self.browser.process.pid).items()
            if hwnd != exclude and cls == MENU_CLASS
        ]
        return matches[0] if len(matches) == 1 else None

    def open_menu_command(self):
        click_main_menu(self.browser, self.frame)
        menu = self.wait("the owned Astra menu", self.popup)
        self.isolated.window_thread(self.browser, menu)
        self.browser.post(menu, WM_CHAR, ord("o"), 1)  # T&ools
        tools = self.wait("the owned Tools submenu", lambda: self.popup(exclude=menu))
        self.isolated.window_thread(self.browser, tools)
        self.browser.post(tools, WM_CHAR, ord("d"), 1)  # &Developer tools
        self.wait(
            "the owned menus to dismiss",
            lambda: not any(
                cls == MENU_CLASS for cls, _ in self.windows(self.browser.process.pid).values()
            ),
        )

    def devtools(self):
        matches = []
        for hwnd, (cls, title) in self.windows(self.webview_pid).items():
            if (
                cls.startswith("Chrome_WidgetWin_")
                and title.casefold().startswith(("devtools", "developer tools"))
                and self.url.removeprefix("http://") in title
            ):
                matches.append((hwnd, cls, title))
        if len(matches) > 1:
            raise SmokeFailure("Multiple DevTools windows identify the loopback tab")
        return matches[0] if matches else None

    def page_state(self):
        ready = self.fixture.observed(1)
        if ready is None:
            return None
        with self.fixture.lock:
            revision = self.fixture.documents[1]
        expected = (f"{fixture_title(1, revision)} \u2014 Astra", self.url)
        if ready.document == revision and self.browser.state(self.frame) == expected:
            return ready
        return None

    def check(self, name, invoke, original, checks):
        if self.devtools():
            raise SmokeFailure(f"DevTools is already open before {name}")
        invoke()
        try:
            window, cls, title = self.wait(f"the WebView2 DevTools window after {name}", self.devtools)
        except SmokeFailure as error:
            details = list(self.windows(self.webview_pid).values())
            raise SmokeFailure(f"{error}. WebView2 windows: {details!r}") from error

        def window_visible():
            return self.native.pid(window) == self.webview_pid and self.native.visible(window)

        try:
            if self.page_state() != original:
                raise SmokeFailure(f"{name} changed the inspected page")
        finally:
            # The DevTools window can belong to WebView2, so check the PID
            # against the original frame's render widget before closing it.
            if window_visible():
                self.isolated.window_thread(self.browser, window)
                if self.devtools() == (window, cls, title):
                    if not self.native.post_message(window, WM_CLOSE, 0, 0):
                        raise win_error("PostMessageW(WM_CLOSE) to DevTools")
        self.wait("the owned DevTools window to close", lambda: not window_visible())
        if self.page_state() != original:
            raise SmokeFailure(f"Closing DevTools after {name} changed the inspected page")
        checks[name] = {
            "window_class": cls,
            "window_title": title,
            "fixture_document": original.document,
            "closed": True,
        }
        print(f"PASS  {name}", flush=True)

    def run(self, checks):
        def frame_with_address():
            frames = self.browser.frames()
            return frames[0] if len(frames) == 1 and self.browser.address(frames[0]) else None

        self.frame = self.wait("one owned Astra frame with a native address edit", frame_with_address)
        self.isolated.window_thread(self.browser, self.frame)
        self.browser.navigate(self.frame, self.url)
        original = self.wait("the loaded loopback tab", self.page_state)
        render, _ = self.wait(
            "the owned WebView2 render widget",
            lambda: self.isolated.target(self.browser, self.frame),
        )
        self.webview_pid = self.native.pid(render)
        if not self.webview_pid:
            raise SmokeFailure("The loopback WebView2 widget disappeared")
        self.check("F12", lambda: self.browser.key(self.frame, VK_F12), original, checks)
        self.check("Tools > Developer tools", self.open_menu_command, original, checks)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    if sys.platform != "win32" or not args.exe.is_file():
        parser.error("Provide an existing Windows Astra executable")
    check_desktop()
    args.out.mkdir(parents=True, exist_ok=True)
    with args.exe.open("rb") as executable:
        report = {
            "exe": str(args.exe),
            "sha256": hashlib.file_digest(executable, "sha256").hexdigest(),
            "desktop_mode": "isolated",
            "keyboard_input": "Win32 messages queued to the owned Astra frame",
            "checks": {},
        }
    try:
        isolated = IsolatedWheel()
        with (
            tempfile.TemporaryDirectory(prefix="astra-developer-live-", ignore_cleanup_errors=True) as profile,
            loopback_tabs() as fixture,
        ):
            browser = Browser(isolated.native(), args.exe, Path(profile), args.out, restore=False)
            try:
                DeveloperTools(browser, isolated, fixture).run(report["checks"])
            finally:
                close(browser)
        report["status"] = "passed"
    except (OSError, SmokeFailure, subprocess.SubprocessError) as error:
        report.update(status="failed", failure=str(error))
        print(f"FAIL  {error}", file=sys.stderr, flush=True)
    (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
