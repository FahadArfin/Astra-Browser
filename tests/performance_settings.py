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

from keyboard_nav import GuiThreadInfo
from settings_tab import (
    SEARCH_RESULTS, SETTINGS_SEARCH, SETTINGS_URL, close_settings_tab, commit_settings,
    discard_settings, find_settings_tab, notify_combo_changed, replace_settings_text,
    select_settings_category, settings_category_is_current, wait_for_settings_tab,
)
from smoke import PW_RENDERFULLCONTENT, VK_CONTROL, SmokeFailure, WM_SETTEXT, bind, win_error
from wizard import (
    BM_CLICK, BM_GETCHECK, SOURCE_FIXTURE_TITLE, WizardBrowser, assert_equal, disposable_workspace, read_session,
    run_server,
)


MEMORY_MODE = 130
SLEEP_DELAY = 131
MEMORY_TARGET = 132
SLEEP_EXCLUSIONS = 133
PERFORMANCE_CHECKBOXES = {"tab_previews": 134, "release_sleepers": 135, "auto_native_player": 136}
START_FRESH = 101
WM_COMMAND = 0x0111
CB_GETCURSEL = 0x0147
CB_GETLBTEXT = 0x0148
CB_SELECTSTRING = 0x014D
CB_ERR = ctypes.c_size_t(-1).value
TARGET_MODE = "Maximum Memory Savings"
TARGET_DELAY = "5"
TARGET_MEMORY = "3072"
EXCLUSION_INPUT = "\r\n".join((
    "*.EXAMPLE.ORG.",
    "https://media.example.net:8443/player",
    "bücher.example",
    "example.org",
))
EXPECTED_EXCLUSIONS = ["example.org", "media.example.net", "xn--bcher-kva.example"]


class SettingsBrowser(WizardBrowser):
    def scalar(self, window, message, value=0, extra=0):
        self.require_owned(window)
        result = ctypes.c_size_t()
        if not self.native.send_timeout(
            window, message, value, extra, 0x23, 750, ctypes.byref(result)
        ):
            raise win_error("SendMessageTimeoutW")
        return ctypes.c_ssize_t(result.value).value

    def settings_frame(self):
        return self.wait("Astra browser frame", lambda: next(iter(self.frames()), None))

    def open_settings(self, category):
        frame = self.settings_frame()
        self.menu_command("s")
        pane = wait_for_settings_tab(self, self.wait, frame)
        select_settings_category(self, pane, category, self.wait)
        return pane

    def performance(self):
        return self.open_settings("Performance")

    def close_settings(self, pane):
        close_settings_tab(self, self.wait, self.settings_frame(), pane)

    def save_settings(self, pane, *, close=True):
        commit_settings(self, self.wait, pane)
        if close:
            self.close_settings(pane)

    def search_settings(self, pane, query, expected):
        LB_GETCOUNT, LB_GETTEXT, LB_SETCURSEL, LBN_DBLCLK = 0x018B, 0x0189, 0x0186, 2
        self.set_edit(pane, SETTINGS_SEARCH, query, "Settings search")
        results = self.control(pane, SEARCH_RESULTS)
        for index in range(self.scalar(results, LB_GETCOUNT)):
            text = ctypes.create_unicode_buffer(512)
            self.send(results, LB_GETTEXT, index, text)
            if text.value == expected:
                assert_equal(self.scalar(results, LB_SETCURSEL, index), index, "Settings search result selected")
                self.scalar(pane, WM_COMMAND, (LBN_DBLCLK << 16) | SEARCH_RESULTS, results)
                return
        raise SmokeFailure(f"Missing Settings search result {expected!r}")

    def wait_for_setting_focus(self, control):
        info = GuiThreadInfo(size=ctypes.sizeof(GuiThreadInfo))
        thread = self.native.window_pid(control, None)
        get_info = bind(ctypes.WinDLL("user32.dll"), "GetGUIThreadInfo", wintypes.BOOL, wintypes.DWORD,
                        ctypes.POINTER(GuiThreadInfo))
        self.wait("focus on the matching Settings field",
                  lambda: get_info(thread, ctypes.byref(info)) and info.focus == control)

    def preferences(self, dialog):
        return {
            "mode": self.mode(self.control(dialog, MEMORY_MODE)),
            "sleep_minutes": int(self.edit_text(self.control(dialog, SLEEP_DELAY))),
            "memory_mb": int(self.edit_text(self.control(dialog, MEMORY_TARGET))),
            "exclusions": self.edit_text(self.control(dialog, SLEEP_EXCLUSIONS)).splitlines(),
            **{key: self.checkbox_state(self.control(dialog, identifier))
               for key, identifier in PERFORMANCE_CHECKBOXES.items()},
        }

    def mode(self, combo):
        index = self.scalar(combo, CB_GETCURSEL)
        if index < 0:
            raise SmokeFailure("The performance mode combo has no selected value")
        text = ctypes.create_unicode_buffer(256)
        if self.send(combo, CB_GETLBTEXT, index, text) == CB_ERR:
            raise SmokeFailure("Could not read the selected performance mode")
        return text.value

    def set_mode(self, dialog, label):
        combo = self.control(dialog, MEMORY_MODE)
        mode = ctypes.create_unicode_buffer(label)
        if self.send(combo, CB_SELECTSTRING, CB_ERR, mode) == CB_ERR:
            raise SmokeFailure(f"Performance mode {label!r} is missing")
        assert_equal(self.mode(combo), label, "Selected performance mode")
        notify_combo_changed(self, dialog, combo, MEMORY_MODE)

    def set_edit(self, dialog, identifier, value, label):
        edit = self.control(dialog, identifier)
        if not self.send(edit, WM_SETTEXT, 0, ctypes.create_unicode_buffer(value)):
            raise SmokeFailure(f"The {label} field rejected the test input")
        assert_equal(self.edit_text(edit), value, f"Entered {label}")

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
    defaults = {"mode": "Balanced", "sleep_minutes": 15, "memory_mb": 2048, "exclusions": [],
                "tab_previews": True, "release_sleepers": False, "auto_native_player": False}
    expected = {"mode": TARGET_MODE, "sleep_minutes": int(TARGET_DELAY),
                "memory_mb": int(TARGET_MEMORY), "exclusions": EXPECTED_EXCLUSIONS,
                "tab_previews": False, "release_sleepers": True, "auto_native_player": True}
    with disposable_workspace() as workspace, run_server() as server:
        profile = workspace / "data"
        database = profile / "profiles" / "Default" / "session.sqlite3"
        browser = SettingsBrowser(exe, profile, out, server.server_port, timeout)
        try:
            browser.click_task(browser.dialog("Astra setup"), START_FRESH)
            browser.wait("initial settings to reach SQLite", lambda: read_session(database))
            frame = browser.settings_frame()
            page = server.url("imported/0")
            browser.navigate(frame, page)
            original = (f"{SOURCE_FIXTURE_TITLE} — Astra", page)
            browser.wait("loopback page to load", lambda: browser.state(frame) == original)
            dialog = browser.open_settings("Appearance")
            browser.wait("the native address to identify Settings", lambda: browser.state(frame)[1] == SETTINGS_URL)
            browser.search_settings(dialog, "sleep delay", "Sleep delay in minutes  ·  System and performance")
            browser.wait("search to open Performance",
                         lambda: settings_category_is_current(browser, dialog, "Performance"))
            browser.wait_for_setting_focus(browser.control(dialog, SLEEP_DELAY))
            previous = browser.preferences(dialog)
            assert_equal(previous, defaults, "Fresh profile performance settings")
            browser.set_mode(dialog, TARGET_MODE)
            browser.set_edit(dialog, SLEEP_DELAY, TARGET_DELAY, "sleep delay")
            browser.set_edit(dialog, MEMORY_TARGET, TARGET_MEMORY, "memory target")
            exclusions = browser.control(dialog, SLEEP_EXCLUSIONS)
            replace_settings_text(browser, exclusions, EXCLUSION_INPUT)
            assert_equal(browser.edit_text(exclusions), EXCLUSION_INPUT, "Entered site exclusions")
            for key, identifier in PERFORMANCE_CHECKBOXES.items():
                control = browser.control(dialog, identifier)
                browser.post(control, BM_CLICK)
                browser.wait(f"{key} checkbox to toggle",
                             lambda: browser.checkbox_state(control) == expected[key])
            browser.key(browser.control(dialog, SLEEP_DELAY), ord("1"), VK_CONTROL)
            browser.wait("the original tab to work while Settings is open", lambda: (
                browser.state(frame) == original and find_settings_tab(browser, frame) is None
                and browser.owns(dialog)
            ))
            browser.navigate(frame, SETTINGS_URL)
            assert_equal(wait_for_settings_tab(browser, browser.wait, frame), dialog, "Reused Settings pane")
            assert_equal(browser.preferences(dialog)["sleep_minutes"], int(TARGET_DELAY), "Draft after tab switch")
            browser.save_settings(dialog, close=False)
            assert_equal(find_settings_tab(browser, frame), dialog, "Settings pane after Save changes")
            assert_equal(browser.preferences(dialog), expected, "Normalized preferences after saving")
            browser.set_edit(dialog, SLEEP_DELAY, "7", "unsaved sleep delay")
            discard_settings(browser, browser.wait, dialog)
            assert_equal(browser.preferences(dialog), expected, "Saved preferences after Reset edits")
            browser.close_settings(dialog)
            browser.wait("the original tab to return after closing Settings", lambda: browser.state(frame) == original)
            browser.open_settings("Performance")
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
            frame = browser.settings_frame()
            dialog = wait_for_settings_tab(browser, browser.wait, frame)
            browser.wait("the restored address to identify Settings", lambda: browser.state(frame)[1] == SETTINGS_URL)
            select_settings_category(browser, dialog, "Performance", browser.wait)
            assert_equal(browser.preferences(dialog), expected, "Relaunched performance settings")
            screenshot = browser.capture(dialog, PW_RENDERFULLCONTENT)
            if len(set(screenshot.samples())) < 4:
                raise SmokeFailure("The native settings capture did not contain visible controls")
            screenshot.save(out / "performance-settings.png")
            browser.key(frame, ord("1"), VK_CONTROL)
            browser.wait("the adjacent loopback tab to restore", lambda: browser.state(frame) == original)
            browser.navigate(frame, SETTINGS_URL)
            assert_equal(wait_for_settings_tab(browser, browser.wait, frame), dialog, "Reused restored Settings pane")
            browser.close_settings(dialog)
            browser.exit_cleanly()
        finally:
            browser.cleanup()

    return {
        "previous": previous,
        "persisted": expected,
        "verified_after_relaunch": True,
        "native_tab_routes_and_reset_verified": True,
        "restored_as_native_tab": True,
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
    print("PASS  Verified performance settings defaults, persistence and relaunch.")


if __name__ == "__main__":
    main()
