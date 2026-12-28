"""Save and reopen Astra's performance preferences in a disposable Windows profile."""

import argparse
import ctypes
from ctypes import wintypes
import hashlib
import json
from pathlib import Path
import sqlite3
import subprocess
import sys

from smoke import PW_RENDERFULLCONTENT, SmokeFailure, WM_CLOSE, WM_SETTEXT, win_error
from wizard import (
    BM_CLICK, BM_GETCHECK, IDOK, WizardBrowser, assert_equal, disposable_workspace, read_session,
    run_server,
)


SETTINGS_TITLE = "Astra Browser Settings"
PERFORMANCE_PANE = 2
TAB_CONTROL = 100
MEMORY_MODE = 130
SLEEP_DELAY = 131
PERFORMANCE_CHECKBOXES = {"tab_previews": 134, "release_sleepers": 135}
START_FRESH = 101
TCM_GETCURSEL = 0x130B
WM_LBUTTONDOWN = 0x0201
WM_LBUTTONUP = 0x0202
WM_COMMAND = 0x0111
CB_GETCURSEL = 0x0147
CB_GETLBTEXT = 0x0148
CB_SELECTSTRING = 0x014D
CB_ERR = ctypes.c_size_t(-1).value
TARGET_MODE = "Maximum Memory Savings"
TARGET_DELAY = "5"


class SettingsBrowser(WizardBrowser):
    def scalar(self, window, message, value=0, extra=0):
        self.require_owned(window)
        result = ctypes.c_size_t()
        if not self.native.send_timeout(
            window, message, value, extra, 0x23, 750, ctypes.byref(result)
        ):
            raise win_error("SendMessageTimeoutW")
        return ctypes.c_ssize_t(result.value).value

    def performance(self):
        self.menu_command("s")
        dialog = self.dialog(SETTINGS_TITLE)
        tabs = self.control(dialog, TAB_CONTROL)
        bounds = wintypes.RECT()
        if not self.native.window_rect(tabs, ctypes.byref(bounds)):
            raise win_error("GetWindowRect")
        # The English Performance tab is centered about 36% across the native
        # row. Scale the window-local click with the actual dialog width.
        width = bounds.right - bounds.left
        y = max(1, width // 58)
        for fraction in (0.36, 0.33, 0.39):
            if self.scalar(tabs, TCM_GETCURSEL) == PERFORMANCE_PANE:
                break
            point = (y << 16) | round(width * fraction)
            self.scalar(tabs, WM_LBUTTONDOWN, 1, point)
            self.scalar(tabs, WM_LBUTTONUP, 0, point)
        assert_equal(self.scalar(tabs, TCM_GETCURSEL), PERFORMANCE_PANE, "Native tab selection")
        return dialog, self.control(dialog, MEMORY_MODE), self.control(dialog, SLEEP_DELAY)

    def mode(self, combo):
        index = self.scalar(combo, CB_GETCURSEL)
        if index < 0:
            raise SmokeFailure("The performance mode combo has no selected value")
        text = ctypes.create_unicode_buffer(256)
        if self.send(combo, CB_GETLBTEXT, index, text) == CB_ERR:
            raise SmokeFailure("Could not read the selected performance mode")
        return text.value

    def set_mode(self, combo):
        mode = ctypes.create_unicode_buffer(TARGET_MODE)
        if self.send(combo, CB_SELECTSTRING, CB_ERR, mode) == CB_ERR:
            raise SmokeFailure(f"Performance mode {TARGET_MODE!r} is missing")
        assert_equal(self.mode(combo), TARGET_MODE, "Selected performance mode")

    def set_delay(self, edit):
        if not self.send(edit, WM_SETTEXT, 0, ctypes.create_unicode_buffer(TARGET_DELAY)):
            raise SmokeFailure("The sleep-delay field rejected the test input")
        assert_equal(self.edit_text(edit), TARGET_DELAY, "Entered sleep delay")

    def checkbox_state(self, checkbox):
        if not self.is_enabled(checkbox):
            raise SmokeFailure(f"Performance checkbox {self.control_id(checkbox)} is disabled")
        state = self.scalar(checkbox, BM_GETCHECK)
        if state not in (0, 1):
            raise SmokeFailure(f"Unexpected state {state} for checkbox {self.control_id(checkbox)}")
        return bool(state)

    def exit_cleanly(self):
        self.menu_command("x")
        assert_equal(self.process.wait(timeout=self.timeout), 0, "Astra clean exit")


def run(exe, out, timeout):
    defaults = {"mode": "Balanced", "sleep_minutes": 15,
                "tab_previews": True, "release_sleepers": False}
    expected = {"mode": TARGET_MODE, "sleep_minutes": int(TARGET_DELAY),
                "tab_previews": False, "release_sleepers": True}
    with disposable_workspace() as workspace, run_server() as server:
        profile = workspace / "data"
        database = profile / "profiles" / "Default" / "session.sqlite3"
        browser = SettingsBrowser(exe, profile, out, server.server_port, timeout)
        try:
            browser.click_task(browser.dialog("Astra setup"), START_FRESH)
            browser.wait("initial settings to reach SQLite", lambda: read_session(database))
            dialog, mode, delay = browser.performance()
            previous = {"mode": browser.mode(mode), "sleep_minutes": int(browser.edit_text(delay))}
            checkboxes = {key: browser.control(dialog, identifier)
                          for key, identifier in PERFORMANCE_CHECKBOXES.items()}
            previous.update({key: browser.checkbox_state(control)
                             for key, control in checkboxes.items()})
            assert_equal(previous, defaults, "Fresh profile performance settings")
            browser.set_mode(mode)
            browser.set_delay(delay)
            for key, control in checkboxes.items():
                browser.post(control, BM_CLICK)
                browser.wait(f"{key} checkbox to toggle",
                             lambda: browser.checkbox_state(control) == expected[key])
            browser.post(dialog, WM_COMMAND, IDOK)
            browser.wait("saved settings dialog to close", lambda: dialog not in browser.owned_windows())
            browser.exit_cleanly()
        finally:
            browser.cleanup()

        saved = read_session(database)
        if not saved or (0, 0, 0) not in saved[0]:
            raise SmokeFailure("The disposable profile is missing its SQLite settings row")
        settings = saved[0][(0, 0, 0)]
        assert_equal({key: settings.get(key) for key in expected}, expected, "Persisted settings")

        restart_out = out / "restart"
        restart_out.mkdir(exist_ok=True)
        browser = SettingsBrowser(exe, profile, restart_out, server.server_port, timeout)
        try:
            dialog, mode, delay = browser.performance()
            assert_equal(browser.mode(mode), TARGET_MODE, "Relaunched performance mode")
            assert_equal(browser.edit_text(delay), TARGET_DELAY, "Relaunched sleep delay")
            for key, identifier in PERFORMANCE_CHECKBOXES.items():
                state = browser.checkbox_state(browser.control(dialog, identifier))
                assert_equal(state, expected[key], f"Relaunched {key} checkbox")
            screenshot = browser.capture(dialog, PW_RENDERFULLCONTENT)
            if len(set(screenshot.samples())) < 4:
                raise SmokeFailure("The native settings capture did not contain visible controls")
            screenshot.save(out / "performance-settings.png")
            browser.post(dialog, WM_CLOSE)
            browser.wait("settings dialog to close", lambda: dialog not in browser.owned_windows())
            browser.exit_cleanly()
        finally:
            browser.cleanup()

    return {
        "previous": previous,
        "persisted": expected,
        "verified_after_relaunch": True,
        "screenshot": "performance-settings.png",
        "screenshot_dimensions": [screenshot.width, screenshot.height],
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--timeout", type=float, default=30)
    args = parser.parse_args()
    if sys.platform != "win32":
        parser.error("This test requires an interactive Windows desktop")
    if not args.exe.is_file() or args.timeout <= 0:
        parser.error("Provide an existing Astra executable and a positive timeout")
    args.out.mkdir(parents=True, exist_ok=True)
    try:
        result = run(args.exe.resolve(), args.out.resolve(), args.timeout)
    except (OSError, SmokeFailure, sqlite3.Error, subprocess.TimeoutExpired) as error:
        parser.exit(1, f"FAIL  {error}\n")
    with args.exe.open("rb") as executable:
        checksum = hashlib.file_digest(executable, "sha256").hexdigest()
    report = {"executable": str(args.exe.resolve()), "sha256": checksum, **result}
    (args.out / "performance-settings-result.json").write_text(
        json.dumps(report, indent=2) + "\n", encoding="utf-8"
    )
    print("PASS  Verified default performance settings and all four changes after relaunch.")


if __name__ == "__main__":
    main()
