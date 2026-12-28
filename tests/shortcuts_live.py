"""Exercise native shortcut settings in an owned Windows browser and disposable profile."""

import argparse
import ctypes
from ctypes import wintypes
import hashlib
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
import time

from keyboard_nav import GuiThreadInfo
from performance_settings import SETTINGS_TITLE, TAB_CONTROL, TCM_GETCURSEL, SettingsBrowser
from smoke import (
    SmokeFailure, VK_CONTROL, VK_RETURN, VK_SHIFT, WM_CLOSE, WM_SETTEXT, bind, loopback_fixture,
    win_error,
)
from wizard import BM_CLICK, IDOK, assert_equal, disposable_workspace, read_session


SHORTCUTS_PANE = 4
START_FRESH = 101
COMMANDS = 150
CHANGE = 151
RESTORE = 152
PROMPT_EDIT = 100
LB_GETCOUNT = 0x018B
LB_GETTEXT = 0x0189
LB_SETCURSEL = 0x0186
WM_LBUTTONDOWN = 0x0201
WM_LBUTTONUP = 0x0202
VK_F5 = 0x74
RELOAD = "Reload"
REMAP = "Ctrl+Enter"


class ShortcutBrowser(SettingsBrowser):
    def shortcuts(self):
        self.menu_command("s")
        dialog = self.dialog(SETTINGS_TITLE)
        tabs = self.control(dialog, TAB_CONTROL)
        bounds = wintypes.RECT()
        if not self.native.window_rect(tabs, ctypes.byref(bounds)):
            raise win_error("GetWindowRect")
        width = bounds.right - bounds.left
        # Scan only the tab captions' top row. Prefer the Shortcuts end of the row.
        y = max(1, width // 58)
        for x in range(width * 5 // 6, 0, -max(1, width // 60)):
            if self.scalar(tabs, TCM_GETCURSEL) == SHORTCUTS_PANE:
                break
            point = (y << 16) | x
            self.scalar(tabs, WM_LBUTTONDOWN, 1, point)
            self.scalar(tabs, WM_LBUTTONUP, 0, point)
        assert_equal(self.scalar(tabs, TCM_GETCURSEL), SHORTCUTS_PANE, "Shortcuts tab")
        return dialog

    def reload_row(self, dialog):
        control = self.control(dialog, COMMANDS)
        count = self.scalar(control, LB_GETCOUNT)
        if not 0 < count <= 512:
            raise SmokeFailure(f"Unexpected browser shortcut count {count}")
        for index in range(count):
            row = ctypes.create_unicode_buffer(4096)
            if self.send(control, LB_GETTEXT, index, row) == ctypes.c_size_t(-1).value:
                raise SmokeFailure(f"Could not read shortcut row {index}")
            label, separator, binding = row.value.partition("  ·  ")
            if separator and label == RELOAD:
                return control, index, binding
        raise SmokeFailure("Reload shortcut is missing from the native settings list")

    def expect_binding(self, dialog, binding):
        control, index, actual = self.reload_row(dialog)
        assert_equal(actual, binding, "Reload shortcut shown by Settings")
        assert_equal(self.scalar(control, LB_SETCURSEL, index), index, "Select Reload")

    def change_binding(self, dialog, binding, *, conflict=None):
        self.post(self.control(dialog, CHANGE), BM_CLICK)
        prompt = self.dialog("Change shortcut")
        if conflict is not None:
            self.set_edit(prompt, PROMPT_EDIT, conflict, "conflicting shortcut")
            self.post(self.control(prompt, IDOK), BM_CLICK)
            notice = self.dialog("Shortcut already assigned")
            text = self.edit_text(self.control(notice, PROMPT_EDIT))
            if "Close tab" not in text:
                raise SmokeFailure(f"The conflict dialog did not identify the current command: {text}")
            self.post(self.control(notice, IDOK), BM_CLICK)
            prompt = self.dialog("Change shortcut")
        self.set_edit(prompt, PROMPT_EDIT, binding, "replacement shortcut")
        self.post(self.control(prompt, IDOK), BM_CLICK)
        self.wait(f"Reload editor row to show {binding}", lambda: self.reload_row(dialog)[2] == binding)

    def close_settings(self, dialog, *, save):
        if save:
            self.post(self.control(dialog, IDOK), BM_CLICK)
        else:
            self.post(dialog, WM_CLOSE)
        self.wait("Settings dialog to close", lambda: not self.owns(dialog))

    def frame(self):
        return self.wait("Astra browser frame", lambda: next(iter(self.frames()), None))

    def draft_address(self, frame, url):
        edit = self.address(frame)
        user = ctypes.WinDLL("user32", use_last_error=True)
        gui_info = bind(user, "GetGUIThreadInfo", wintypes.BOOL, wintypes.DWORD,
                        ctypes.POINTER(GuiThreadInfo))
        thread = self.native.window_pid(frame, None)
        if not thread or not edit:
            raise SmokeFailure("Could not identify the fixture frame's native address edit")

        def address_focused():
            info = GuiThreadInfo(size=ctypes.sizeof(GuiThreadInfo))
            if not gui_info(thread, ctypes.byref(info)):
                raise win_error("GetGUIThreadInfo")
            return info.focus == edit

        self.key(frame, ord("L"), VK_CONTROL)
        self.wait("native address focus", address_focused)
        if not self.send(edit, WM_SETTEXT, 0, ctypes.create_unicode_buffer(url)):
            raise SmokeFailure("The native address edit rejected the draft fixture URL")
        assert_equal(self.edit_text(edit), url, "Entered draft address")
        return edit

    def reload_key(self, frame, server, key, *modifiers, receiver=None):
        before = server.beacons("one")
        self.key(receiver or frame, key, *modifiers)
        self.wait("reload to render the loopback document", lambda: server.beacons("one") > before)
        return server.beacons("one") - before

    def inert_key(self, frame, server, key, *modifiers, receiver=None):
        before = document_counts(server)
        self.key(receiver or frame, key, *modifiers)
        deadline = time.monotonic() + 0.75
        while time.monotonic() < deadline:
            self.ensure_running()
            assert_equal(document_counts(server), before, "Document requests after inactive shortcut")
            time.sleep(0.04)

    def load_fixture(self, frame, server, page="one"):
        before = server.beacons(page)
        self.navigate(frame, server.url(page))
        self.wait(f"loopback fixture {page} loaded", lambda: server.beacons(page) > before
                  and self.state(frame) == fixture_state(server, page))

    def close_window_shortcut(self, frame, server):
        self.key(frame, ord("N"), VK_CONTROL)
        other = self.wait("second browser window", lambda: next((
            hwnd for hwnd in self.frames() if hwnd != frame and self.address(hwnd)
        ), None))
        self.load_fixture(other, server, "two")
        self.key(other, ord("T"), VK_CONTROL)
        self.wait("second tab in the second window", lambda: self.state(other)[1] == "")
        self.load_fixture(other, server, "three")
        self.key(other, ord("W"), VK_CONTROL, VK_SHIFT)
        self.wait("Ctrl+Shift+W to close the two-tab window", lambda: self.frames() == [frame])
        assert_equal(self.state(frame), fixture_state(server, "one"), "Surviving window document")


def fixture_state(server, page):
    return f"Astra Fixture {page.title()} — Astra", server.url(page)


def document_counts(server):
    with server.lock:
        return dict(server.documents)


def shortcut_state(database):
    session = read_session(database)
    return (session[0].get((0, 0, 0)) or {}).get("shortcuts", {}) if session else None


def exercise(exe, out, timeout, report):
    with disposable_workspace() as workspace, loopback_fixture() as server:
        profile = workspace / "data"
        database = profile / "profiles" / "Default" / "session.sqlite3"
        browser = ShortcutBrowser(exe, profile, out, server.server_port, timeout)
        try:
            browser.click_task(browser.dialog("Astra setup"), START_FRESH)
            frame = browser.frame()
            browser.load_fixture(frame, server)
            assert_equal(browser.reload_key(frame, server, VK_F5), 1, "Default F5 reload")

            dialog = browser.shortcuts()
            browser.expect_binding(dialog, "Ctrl+R")
            browser.change_binding(dialog, REMAP, conflict="Ctrl+W")
            browser.close_settings(dialog, save=True)

            edit = browser.draft_address(frame, server.url("two"))
            assert_equal(browser.reload_key(frame, server, VK_RETURN, VK_CONTROL, receiver=edit), 1,
                         "Remapped Ctrl+Enter from the native address edit")
            assert_equal(document_counts(server).get("two", 0), 0, "Requests to the unsubmitted draft")
            browser.inert_key(frame, server, VK_F5)
            browser.inert_key(frame, server, ord("R"), VK_CONTROL)
            report["checks"]["saved_remap"] = {
                "native_conflict": "Ctrl+W belongs to Close tab",
                "binding": REMAP,
                "reloads_from_address": 1,
                "draft_document_requests": 0,
                "former_aliases_inactive": ["F5", "Ctrl+R"],
            }
            browser.exit_cleanly()
        finally:
            browser.cleanup()

        assert_equal(shortcut_state(database), {RELOAD: REMAP}, "Persisted shortcut map")
        restarted = out / "restart"
        restarted.mkdir(exist_ok=True)
        browser = ShortcutBrowser(exe, profile, restarted, server.server_port, timeout)
        try:
            frame = browser.frame()
            browser.load_fixture(frame, server)
            dialog = browser.shortcuts()
            browser.expect_binding(dialog, REMAP)
            browser.close_settings(dialog, save=False)
            assert_equal(browser.reload_key(frame, server, VK_RETURN, VK_CONTROL), 1,
                         "Remapped shortcut after restart")
            report["checks"]["relaunch"] = {"binding": REMAP, "reloads": 1}

            dialog = browser.shortcuts()
            browser.expect_binding(dialog, REMAP)
            browser.change_binding(dialog, "Disabled")
            browser.close_settings(dialog, save=True)
            browser.inert_key(frame, server, VK_RETURN, VK_CONTROL)
            browser.inert_key(frame, server, VK_F5)

            dialog = browser.shortcuts()
            browser.expect_binding(dialog, "Disabled")
            browser.post(browser.control(dialog, RESTORE), BM_CLICK)
            browser.wait("default shortcut in the draft editor", lambda: browser.reload_row(dialog)[2] == "Ctrl+R")
            browser.close_settings(dialog, save=False)
            browser.inert_key(frame, server, VK_F5)
            report["checks"]["disabled_and_cancelled_restore"] = True

            dialog = browser.shortcuts()
            browser.expect_binding(dialog, "Disabled")
            browser.post(browser.control(dialog, RESTORE), BM_CLICK)
            browser.wait("default shortcut in the draft editor", lambda: browser.reload_row(dialog)[2] == "Ctrl+R")
            browser.close_settings(dialog, save=True)
            assert_equal(browser.reload_key(frame, server, VK_F5), 1, "Restored F5 alias")
            assert_equal(browser.reload_key(frame, server, ord("R"), VK_CONTROL), 1, "Restored Ctrl+R alias")
            browser.close_window_shortcut(frame, server)
            report["checks"]["close_window"] = {"binding": "Ctrl+Shift+W", "closed_tabs": 2}
            browser.exit_cleanly()
        finally:
            browser.cleanup()

        assert_equal(shortcut_state(database), {}, "Persisted shortcut map after restoring defaults")
        report["checks"]["restore_default"] = {"aliases": ["F5", "Ctrl+R"], "persisted": True}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--timeout", type=float, default=20)
    args = parser.parse_args()
    exe, out = args.exe.resolve(), args.out.resolve()
    if sys.platform != "win32" or not exe.is_file():
        parser.error("Provide an existing Windows Astra executable")
    if not 0 < args.timeout < float("inf"):
        parser.error("--timeout must be finite and positive")
    out.mkdir(parents=True, exist_ok=True)
    with exe.open("rb") as binary:
        digest = hashlib.file_digest(binary, "sha256").hexdigest()
    report = {
        "executable": str(exe), "sha256": digest, "key_input": "posted owned Win32 frame and EDIT messages",
        "checks": {}, "status": "failed",
    }
    try:
        exercise(exe, out, args.timeout, report)
        report["status"] = "passed"
    except (OSError, SmokeFailure, sqlite3.Error, subprocess.SubprocessError) as error:
        report["error"] = str(error)
    (out / "shortcuts-result.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    if report["status"] == "failed":
        parser.exit(1, f"FAIL  {report['error']}\n")
    print("PASS  Verified the native shortcut editor, remap, disable, restart, and restored aliases.")


if __name__ == "__main__":
    main()
