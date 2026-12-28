"""Exercise Astra's extension manager and panels in an isolated desktop."""

import argparse
from contextlib import closing
import ctypes
from ctypes import wintypes as w
import hashlib
import json
from pathlib import Path
import sqlite3
import subprocess
import sys

from features import GW_OWNER, LB_GETCOUNT, LB_GETTEXT, LB_SETCURSEL
from isolated_checks import check_desktop
from performance_settings import START_FRESH, SettingsBrowser, WM_COMMAND
from smoke import WM_CLOSE, WM_SETTEXT, SmokeFailure, bind, loopback_fixture
from wheel_live import IsolatedWheel
from wizard import IDOK, WM_CHAR, WM_CONTEXTMENU, disposable_workspace


NAME = "Astra Panel Fixture"
EMPTY = "Extensions · No add-ons installed"
MANAGER = "Extensions for this profile"
ENABLED = f"Manage {NAME} · Enabled"
DISABLED = f"Manage {NAME} · Disabled"
OPTIONS = "Open extension settings…"
POPUP = "Open extension action page…"
PANEL_CLASS = "AstraExtensionPanel"
SETTINGS_KEY = "WHERE kind=0 AND owner=0 AND position=0"


def make_extension(folder):
    folder.mkdir()
    manifest = {
        "manifest_version": 3,
        "name": NAME,
        "version": "1.0",
        "options_ui": {"page": "options.html"},
        "action": {"default_popup": "popup.html"},
    }
    (folder / "manifest.json").write_text(json.dumps(manifest), encoding="utf-8")
    for page, title in [("options", "Fixture options"), ("popup", "Fixture action")]:
        (folder / f"{page}.html").write_text(
            f'<!doctype html><meta charset="utf-8"><title>{title}</title><h1>{title}</h1>',
            encoding="utf-8",
        )


class PanelBrowser(SettingsBrowser):
    def __init__(self, exe, profile, out, port):
        isolated_native = IsolatedWheel().native()
        super().__init__(exe, profile, out, port, timeout=8)
        self.native = isolated_native
        user = ctypes.WinDLL("user32", use_last_error=True)
        self.get_window = bind(user, "GetWindow", w.HWND, w.HWND, w.UINT)

    def first_frame(self):
        return self.wait("Astra's browser frame", lambda: next(iter(self.frames()), None))

    def owned_dialog(self, frame, title):
        dialog = self.dialog(title)
        self.require_owned(frame)
        if self.get_window(dialog, GW_OWNER) != frame:
            raise SmokeFailure(f"{title!r} belongs to a different browser window")
        return dialog

    def open_manager(self, frame, title):
        def menu(exclude=None):
            return next((hwnd for hwnd in self.owned_windows()
                         if hwnd != exclude and self.class_of(hwnd) == "#32768"), None)

        self.post(frame, WM_CONTEXTMENU, frame, -1)
        main = self.wait("Astra's main menu", menu)
        self.post(main, WM_CHAR, ord("o"), 1)  # T&ools
        tools = self.wait("Astra's Tools submenu", lambda: menu(main))
        self.post(tools, WM_CHAR, ord("e"), 1)  # &Extensions
        return self.owned_dialog(frame, title)

    def rows(self, dialog):
        control = self.control(dialog, 102)
        count = self.scalar(control, LB_GETCOUNT)
        if not 0 <= count <= 64:
            raise SmokeFailure("Unexpected number of rows in the extension manager")
        rows = []
        for index in range(count):
            row = ctypes.create_unicode_buffer(4096)
            if self.send(control, LB_GETTEXT, index, row) == ctypes.c_size_t(-1).value:
                raise SmokeFailure("Could not read a row in the extension manager")
            rows.append(row.value)
        return control, rows

    def choose(self, dialog, text, prefix=False):
        control, rows = self.rows(dialog)
        matches = [index for index, row in enumerate(rows)
                   if row == text or (prefix and row.startswith(text))]
        if len(matches) != 1 or self.scalar(control, LB_SETCURSEL, matches[0]) != matches[0]:
            raise SmokeFailure(f"Could not select {text!r} in the extension manager")
        self.post(dialog, WM_COMMAND, IDOK)

    def choose_folder(self, frame, folder):
        def folder_dialog():
            for hwnd in self.owned_windows():
                if (self.class_of(hwnd) == "#32770"
                        and self.get_window(hwnd, GW_OWNER) == frame
                        and any(self.class_of(child) == "SysTreeView32"
                                for child in self.owned_windows(hwnd))):
                    return hwnd
            return None

        self.require_owned(frame)
        dialog = self.wait("Astra's folder picker", folder_dialog)
        edit = self.wait("folder path edit", lambda: next((
            hwnd for hwnd in self.owned_windows(dialog)
            if self.class_of(hwnd) == "Edit" and self.is_enabled(hwnd)
        ), None))
        if (not self.send(edit, WM_SETTEXT, 0, ctypes.create_unicode_buffer(str(folder)))
                or Path(self.edit_text(edit)) != folder):
            raise SmokeFailure("The folder picker did not accept the fixture path")
        button = self.control(dialog, IDOK)
        self.wait("folder picker OK to become available", lambda: self.is_enabled(button))
        self.require_owned(button)
        self.post(dialog, WM_COMMAND, IDOK, button)

    def confirm(self, frame, title, expected):
        dialog = self.owned_dialog(frame, title)
        detail = self.edit_text(self.control(dialog, 100))
        if not all(fragment in detail for fragment in expected):
            raise SmokeFailure(f"{title!r} did not identify the generated fixture")
        self.post(dialog, WM_COMMAND, IDOK)

    def panels(self, frame):
        self.require_owned(frame)
        return [hwnd for hwnd in self.owned_windows()
                if self.class_of(hwnd) == PANEL_CLASS and self.get_window(hwnd, GW_OWNER) == frame]

    def panel_ready(self, frame, prefix):
        title = f"{prefix} · \u2068{NAME}\u2069 · Astra"

        def ready():
            for panel in self.panels(frame):
                if self.caption(panel) != title:
                    continue
                for child in self.owned_windows(panel):
                    if self.get_parent(child) != panel or self.class_of(child).lower() != "static":
                        continue
                    status = self.edit_text(child)
                    if status.startswith("Could not open this extension page."):
                        raise SmokeFailure(status)
                    if not status:
                        # Astra exposes this host only after verified profile navigation.
                        return panel
            return None

        return self.wait(f"ready {prefix.lower()} panel", ready)


def enable_extensions(exe, profile, out, port):
    browser = PanelBrowser(exe, profile, out, port)
    try:
        setup = browser.dialog("Astra setup")
        browser.click_task(setup, START_FRESH)
        browser.wait("setup to close", lambda: not browser.owns(setup))
        browser.post(browser.first_frame(), WM_CLOSE)
        if browser.process.wait(timeout=browser.timeout) != 0:
            raise SmokeFailure("Astra could not initialize the disposable profile")
    finally:
        browser.cleanup()
    database = profile / "profiles" / "Default" / "session.sqlite3"
    with closing(sqlite3.connect(database)) as db, db:
        row = db.execute(f"SELECT payload FROM session_rows {SETTINGS_KEY}").fetchone()
        if row is None:
            raise SmokeFailure("The disposable profile has no settings row")
        settings = json.loads(row[0])
        if settings.get("extensions") is not False:
            raise SmokeFailure("Expected the fresh profile's extension opt-in to be off")
        settings["extensions"] = True
        db.execute(f"UPDATE session_rows SET payload=? {SETTINGS_KEY}", (json.dumps(settings),))


def verify(browser, folder, url, checks):
    frame = browser.first_frame()
    browser.wait("browser address control", lambda: browser.address(frame))
    browser.navigate(frame, url)
    state = ("Astra Fixture One — Astra", url)
    browser.wait("loopback fixture tab", lambda: browser.state(frame) == state)
    browser.choose(browser.open_manager(frame, EMPTY), "Install or update from a folder…")
    browser.choose_folder(frame, folder)
    browser.confirm(frame, "Install and enable this extension?", (
        str(folder), NAME, "Version 1.0 (Manifest V3)", "No static content scripts declared.",
        "Permissions\r\nNone declared", "Site access\r\nNone declared",
    ))
    browser.choose(browser.owned_dialog(frame, ENABLED), OPTIONS)
    options = browser.panel_ready(frame, "Extension settings")
    checks.append("The locally reviewed MV3 fixture opened its native settings panel")

    def manage(state, manager):
        browser.choose(manager, f"{NAME}  ·  {state}  ·  ", prefix=True)
        return browser.owned_dialog(frame, f"Manage {NAME} · {state}")

    browser.choose(manage("Enabled", browser.open_manager(frame, MANAGER)), POPUP)
    popup = browser.panel_ready(frame, "Extension action")
    if set(browser.panels(frame)) != {options, popup} or options == popup:
        raise SmokeFailure("Expected two distinct panels owned by the browser frame")
    if browser.state(frame) != state:
        raise SmokeFailure("Opening the panels changed the selected browser tab")
    checks.append("The fixture opened its separate native action panel")

    browser.choose(manage("Enabled", browser.open_manager(frame, MANAGER)), "Disable")
    listing = browser.owned_dialog(frame, MANAGER)
    browser.wait("both native panels to close on disable",
                 lambda: not browser.owns(options) and not browser.owns(popup))
    disabled = manage("Disabled", listing)
    _, rows = browser.rows(disabled)
    if OPTIONS in rows or POPUP in rows:
        raise SmokeFailure("A disabled extension still offered a panel action")
    checks.append("Disabling closed both panels and hid the actions in the manager")

    browser.choose(disabled, "Enable…")
    browser.confirm(frame, "Enable this extension?", (NAME,))
    browser.choose(manage("Enabled", browser.owned_dialog(frame, MANAGER)), POPUP)
    popup = browser.panel_ready(frame, "Extension action")
    browser.choose(manage("Enabled", browser.open_manager(frame, MANAGER)), "Remove…")
    browser.confirm(frame, "Remove this extension?", (NAME,))
    empty = browser.owned_dialog(frame, EMPTY)
    browser.wait("the action panel to close on removal", lambda: not browser.owns(popup))
    if any(row.startswith(NAME) for row in browser.rows(empty)[1]):
        raise SmokeFailure("The removed extension still appears in the manager")
    checks.append("Removing the re-enabled fixture closed its action panel and cleared its row")
    browser.post(empty, WM_CLOSE)


def run(exe, out, checks):
    with disposable_workspace() as workspace, loopback_fixture() as server:
        folder = workspace / "fixture"
        profile = workspace / "data"
        make_extension(folder)
        setup = out / "setup"
        setup.mkdir()
        enable_extensions(exe, profile, setup, server.server_port)
        browser = PanelBrowser(exe, profile, out, server.server_port)
        try:
            verify(browser, folder, server.url("one"), checks)
        finally:
            browser.cleanup()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    exe = args.exe.resolve()
    if sys.platform != "win32" or not exe.is_file() or exe.name.lower() != "astra.exe":
        parser.error("Run on Windows with an Astra executable")
    check_desktop()
    out = args.out.resolve()
    out.mkdir(parents=True, exist_ok=False)
    with exe.open("rb") as stream:
        report = {"sha256": hashlib.file_digest(stream, "sha256").hexdigest(), "checks": []}
    try:
        run(exe, out, report["checks"])
        report["status"] = "passed"
    except (OSError, SmokeFailure, sqlite3.Error, subprocess.SubprocessError) as error:
        report.update(status="failed", failure=str(error))
    result = json.dumps(report, indent=2)
    (out / "results.json").write_text(result + "\n", encoding="utf-8")
    print(result)
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
