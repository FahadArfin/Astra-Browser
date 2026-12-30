"""Exercise Astra's extension panels and Task Manager attribution in an isolated desktop."""

import argparse
import tracker_preset_live
from contextlib import closing
import ctypes
from ctypes import wintypes as w
import hashlib
import json
from pathlib import Path
import re
import sqlite3
import subprocess
import sys

from features import GW_OWNER, LB_GETCOUNT, LB_GETTEXT, LB_SETCURSEL
from isolated_checks import check_desktop
from performance_settings import START_FRESH, SettingsBrowser, WM_COMMAND
from smoke import VK_CONTROL, VK_SHIFT, WM_CLOSE, WM_SETTEXT, SmokeFailure, bind, loopback_fixture
from tabflows import VK_ESCAPE
from wheel_live import IsolatedWheel
from msaa_live import click_main_menu
from wizard import IDOK, WM_CHAR, disposable_workspace


NAME = "Astra Panel Fixture"
DISPLAY_NAME = f"\u2068{NAME}\u2069"
EMPTY = "Extensions"
MANAGER = "Extensions"
INSTALL = "Install or update from folder…"
INSTALL_TITLE = "Install and enable this extension?"
IDCANCEL = 2
ENABLED = f"{DISPLAY_NAME} · Enabled"
OPTIONS = "Open extension settings"
POPUP = "Open action page"
POPUP_PICKER = "Open extension action"
NO_POPUP_ACTIONS = "No extension actions available"
VK_F7 = 0x76
PANEL_CLASS = "AstraExtensionPanel"
SETTINGS_KEY = "WHERE kind=0 AND owner=0 AND position=0"
TASK_MANAGER = "Browser Task Manager"
TASK_INVENTORY = "Task Manager · Profile extensions"
ATTRIBUTION = "Extension process attribution"
EXTENSIONS_BUTTON = 115
INSPECT_PROCESS = 101
LOOPBACK_MATCH = "http://127.0.0.1/*"
SCRIPT_MARKER = " · Extension active"


def make_extension(folder, port):
    folder.mkdir()
    smoke_scope = f"http://127.0.0.1:{port}/smoke/*"
    manifest = {
        "manifest_version": 3,
        "name": NAME,
        "version": "1.0",
        "options_ui": {"page": "options.html"},
        "action": {"default_popup": "popup.html"},
        "content_scripts": [{
            "matches": [LOOPBACK_MATCH],
            "include_globs": [smoke_scope],
            "js": ["content.js"],
            "run_at": "document_start",
        }],
        "web_accessible_resources": [{
            "resources": ["exposed.txt"],
            "matches": ["https://asset-scope.invalid/*"],
        }],
    }
    (folder / "manifest.json").write_text(json.dumps(manifest), encoding="utf-8")
    (folder / "exposed.txt").write_text("Astra fixture resource", encoding="utf-8")
    (folder / "content.js").write_text(
        'document.addEventListener("DOMContentLoaded", () => {\n'
        f'  document.title += {json.dumps(SCRIPT_MARKER)};\n'
        '}, { once: true });\n',
        encoding="utf-8",
    )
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

        click_main_menu(self, frame)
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
                raise SmokeFailure(f"Could not read a row in {self.caption(dialog)!r}")
            rows.append(row.value)
        return control, rows

    def choose(self, dialog, text, prefix=False):
        control, rows = self.rows(dialog)
        matches = [index for index, row in enumerate(rows)
                   if row == text or (prefix and row.startswith(text))]
        if len(matches) != 1 or self.scalar(control, LB_SETCURSEL, matches[0]) != matches[0]:
            raise SmokeFailure(f"Could not select {text!r} in {self.caption(dialog)!r}: {rows!r}")
        self.post(dialog, WM_COMMAND, IDOK)
        return rows[matches[0]]

    def open_task_inventory(self, frame):
        self.key(frame, VK_ESCAPE, VK_SHIFT)
        manager = self.owned_dialog(frame, TASK_MANAGER)
        self.post(manager, WM_COMMAND, EXTENSIONS_BUTTON)
        return manager, self.owned_dialog(manager, TASK_INVENTORY)

    def popup_shortcut(self, frame, title=POPUP_PICKER):
        self.key(frame, VK_F7, VK_CONTROL, VK_SHIFT)
        return self.owned_dialog(frame, title)

    def close_dialog(self, dialog):
        self.post(dialog, WM_CLOSE)
        self.wait("owned dialog to close", lambda: not self.owns(dialog))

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

    def checked_prompt(self, frame, title, expected):
        dialog = self.owned_dialog(frame, title)
        detail = self.edit_text(self.control(dialog, 100)).replace("\r\n", "\n")
        if not all(fragment in detail for fragment in expected):
            raise SmokeFailure(f"{title!r} did not show the expected fixture details")
        return dialog

    def confirm(self, frame, title, expected):
        self.post(self.checked_prompt(frame, title, expected), WM_COMMAND, IDOK)

    def panels(self, frame):
        self.require_owned(frame)
        return [hwnd for hwnd in self.owned_windows()
                if self.class_of(hwnd) == PANEL_CLASS and self.get_window(hwnd, GW_OWNER) == frame]

    def panel_ready(self, frame, prefix):
        title = f"{prefix} · {DISPLAY_NAME} · Astra"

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


def enable_extensions(exe, profile, out, port, *, shortcuts=None):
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
        bindings = settings.setdefault("shortcuts", {})
        bindings["OpenExtensionAction"] = "Ctrl+Shift+F7"
        if shortcuts:
            bindings.update(shortcuts)
        db.execute(f"UPDATE session_rows SET payload=? {SETTINGS_KEY}", (json.dumps(settings),))


def verify_task_counters(browser, frame, checks):
    manager, inventory = browser.open_task_inventory(frame)
    row = browser.choose(inventory, f"{NAME} · Enabled · ", prefix=True)
    match = re.fullmatch(
        rf"{re.escape(NAME)} · Enabled · ([1-9]\d*) matching renderers?"
        r"(?: · Other frame addresses observed)? · ([a-p]{32})",
        row,
    )
    if not match:
        raise SmokeFailure(f"The live extension did not have a complete frame match: {row!r}")
    renderer_count, extension_id = int(match[1]), match[2]
    details_title = f"Extension details · {NAME}"
    details = browser.owned_dialog(manager, details_title)
    browser.choose(details, "View frame associations and process counters")
    report_window = browser.owned_dialog(manager, ATTRIBUTION)
    report = browser.edit_text(browser.control(report_window, 100)).replace("\r\n", "\n")
    processes = re.findall(
        r"(?m)^PID ([1-9]\d*) · CPU [^\n]+\n"
        r"Working set [^\n]+ · Private working set (\d+\.\d+) MiB · Private commit (\d+\.\d+) MiB\n"
        r"Dedicated GPU [^\n]+\nMatching frames ([1-9]\d*) · Other frame addresses (\d+)"
        r"(?: · Unreadable frame addresses ([1-9]\d*))?$",
        report,
    )
    pids = {pid for pid, *_ in processes}
    if (
        f"Extension ID\n{extension_id}\n" not in report
        or len(processes) != renderer_count
        or len(pids) != renderer_count
        or sum(int(process[3]) for process in processes) != 2
    ):
        raise SmokeFailure(f"Expected both extension panels in the live renderer report: {report!r}")
    for label, column in (("Private working set", 1), ("Private commit", 2)):
        total = re.search(
            rf"(?m)^{label} (\d+\.\d+) MiB \({renderer_count}/{renderer_count} readable\)$",
            report,
        )
        per_process = sum(float(process[column]) for process in processes)
        # The native report rounds each individual counter and its total independently.
        if not total or float(total[1]) <= 0 or abs(float(total[1]) - per_process) > 0.051 * renderer_count:
            raise SmokeFailure(f"The whole-process {label.lower()} did not reconcile: {report!r}")
    browser.close_dialog(report_window)

    inventory = browser.owned_dialog(manager, TASK_INVENTORY)
    browser.choose(inventory, row)
    details = browser.owned_dialog(manager, details_title)
    pid = min(pids, key=int)
    browser.choose(details, f"Find PID {pid} in Task Manager")
    browser.wait("Task Manager to return from extension details", lambda: browser.is_enabled(manager))
    browser.post(manager, WM_COMMAND, INSPECT_PROCESS)
    inspection = browser.owned_dialog(manager, "Process details")
    reports = [browser.edit_text(child).splitlines()
               for child in browser.owned_windows(inspection)
               if browser.class_of(child).lower() == "edit"]
    observed = next(process for process in processes if process[0] == pid)
    if int(observed[4]):
        roles = ("Mixed extension frames", "Shared extension frames")
    elif observed[5]:
        roles = ("Extension frame match",)
    else:
        roles = ("One extension observed",)
    expected_headers = {f"{role} · PID {pid}" for role in roles}
    if not any(
        lines
        and lines[0] in expected_headers
        and any(line.startswith("Extensions snapshot · ") for line in lines)
        and "Process counters cover the whole renderer." in lines
        and not any(extension_id in line for line in lines)
        for lines in reports
    ):
        raise SmokeFailure(f"Find PID {pid} did not show the expected extension snapshot attribution")
    browser.close_dialog(inspection)
    browser.close_dialog(manager)
    checks.append(f"Task Manager matched both fixture panels to {renderer_count} renderer(s), "
                  f"reconciled whole-process memory totals and verified the snapshot label for PID {pid}")
    return extension_id


def verify_disabled_attribution(browser, frame, extension_id, checks):
    manager, inventory = browser.open_task_inventory(frame)
    _, rows = browser.rows(inventory)
    expected = {
        f"{NAME} · Disabled · {status} · {extension_id}"
        for status in ("No matching frame", "No match in readable frames")
    }
    if len(expected.intersection(rows)) != 1:
        raise SmokeFailure(f"The disabled fixture still matched a renderer or lacked frame data: {rows!r}")
    browser.close_dialog(inventory)
    browser.close_dialog(manager)
    checks.append("A fresh Task Manager snapshot listed the disabled extension without matching frames")


def verify_permission_review(browser, frame, folder, checks):
    manifest = folder / "manifest.json"
    updated = json.loads(manifest.read_bytes())
    smoke_scope = updated["content_scripts"][0]["include_globs"][0]
    optional_site = "https://scope-review.invalid/*"
    identity = (
        str(folder), NAME, "Version 1.0 (Manifest V3)",
        "\n\nSite access\nNone declared\n\n",
        "Content script 1 · Top frame only",
        f'Content script sites\n"{LOOPBACK_MATCH}"',
        f'Include globs\n"{smoke_scope}"',
        'JavaScript  "content.js"',
        "Exposed extension resources · rule 1",
        'Files exposed by this rule\n"exposed.txt"',
        'Sites that can load these files\n"https://asset-scope.invalid/*"',
        "Extensions that can load these files\nNone declared",
    )
    no_required = "\n\nPermissions\nNone declared\n\n"
    optional_host = f'\n\nOptional site access\n"{optional_site}"\n\n'

    def prompt(listing, *sections):
        browser.choose(listing, "Get extensions")
        browser.choose(browser.owned_dialog(frame, "Get extensions"), INSTALL)
        browser.choose_folder(frame, folder)
        return browser.checked_prompt(frame, INSTALL_TITLE, (*identity, *sections))

    initial = browser.open_manager(frame, EMPTY)
    stale = prompt(initial, no_required, "\n\nOptional site access\nNone declared\n\n")
    updated["permissions"] = ["storage"]
    updated["optional_host_permissions"] = [optional_site]
    manifest.write_text(json.dumps(updated), encoding="utf-8")
    browser.post(stale, WM_COMMAND, IDOK)
    error = browser.checked_prompt(frame, "Could not install the extension", (
        "The extension has changed. Review its permissions again.",
    ))
    browser.close_dialog(error)
    empty = browser.owned_dialog(frame, EMPTY)
    checks.append("The native confirmation rejected the edited manifest and refreshed an empty inventory")

    fresh = prompt(empty, '\n\nPermissions\n"storage"\n\n', optional_host)
    browser.post(fresh, WM_COMMAND, IDCANCEL)
    empty = browser.owned_dialog(frame, EMPTY)
    browser.close_dialog(empty)
    browser.wait("previous inventory dialog to close", lambda: not browser.owns(empty))
    empty = browser.open_manager(frame, EMPTY)
    checks.append("A fresh review separated the required API and optional site. "
                  "Cancel left the refreshed inventory empty.")

    del updated["permissions"]
    manifest.write_text(json.dumps(updated), encoding="utf-8")
    current = prompt(empty, no_required, optional_host)
    browser.post(current, WM_COMMAND, IDOK)
    enabled = browser.owned_dialog(frame, ENABLED)
    checks.append("The native manager listed the exposed file and its site separately from optional site access, "
                  "then installed the freshly reviewed manifest")
    return enabled


def verify_content_script(browser, frame, server, page, enabled):
    url = server.url(page)
    before = server.beacons(page)
    browser.navigate(frame, url)
    # The fixture beacons on pageshow, after the content script's DOMContentLoaded handler.
    browser.wait(f"loopback page {page} to finish loading", lambda: server.beacons(page) > before)
    marker = SCRIPT_MARKER if enabled else ""
    state = (f"Astra Fixture {page.title()}{marker} — Astra", url)
    browser.wait(f"fixture title with the extension {'enabled' if enabled else 'inactive'}",
                 lambda: browser.state(frame) == state)
    return state


def verify(browser, folder, server, checks):
    frame = browser.first_frame()
    browser.wait("browser address control", lambda: browser.address(frame))
    verify_content_script(browser, frame, server, "one", enabled=False)
    browser.choose(verify_permission_review(browser, frame, folder, checks), OPTIONS)
    options = browser.panel_ready(frame, "Extension settings")
    checks.append("The locally reviewed MV3 fixture opened its native settings panel")
    state = verify_content_script(browser, frame, server, "two", enabled=True)

    def manage(state, manager):
        browser.choose(manager, f"{DISPLAY_NAME}  ·  {state}")
        return browser.owned_dialog(frame, f"{DISPLAY_NAME} · {state}")

    browser.choose(manage("Enabled", browser.open_manager(frame, MANAGER)), POPUP)
    popup = browser.panel_ready(frame, "Extension action")
    if set(browser.panels(frame)) != {options, popup} or options == popup:
        raise SmokeFailure("Expected two distinct panels owned by the browser frame")
    if browser.state(frame) != state:
        raise SmokeFailure("Opening the panels changed the selected browser tab")
    checks.append("The fixture opened its separate native action panel")
    browser.close_dialog(popup)
    picker = browser.popup_shortcut(frame)
    if browser.rows(picker)[1] != [DISPLAY_NAME]:
        raise SmokeFailure("The keyboard picker did not show exactly the reviewed fixture")
    browser.close_dialog(picker)
    if set(browser.panels(frame)) != {options} or browser.state(frame) != state:
        raise SmokeFailure("Cancelling the extension action picker changed the panels or tab")

    browser.choose(browser.popup_shortcut(frame), DISPLAY_NAME)
    popup = browser.panel_ready(frame, "Extension action")
    if set(browser.panels(frame)) != {options, popup} or browser.state(frame) != state:
        raise SmokeFailure("The shortcut did not open a distinct action panel without changing the tab")
    checks.append("The remapped shortcut offered only the reviewed fixture, supported cancellation, "
                  "and opened the action panel with the source tab preserved")
    extension_id = verify_task_counters(browser, frame, checks)

    browser.choose(manage("Enabled", browser.open_manager(frame, MANAGER)), "Disable extension")
    listing = browser.owned_dialog(frame, MANAGER)
    browser.wait("both native panels to close on disable",
                 lambda: not browser.owns(options) and not browser.owns(popup))
    browser.close_dialog(listing)
    browser.close_dialog(browser.popup_shortcut(frame, NO_POPUP_ACTIONS))
    if browser.panels(frame):
        raise SmokeFailure("The keyboard shortcut opened a panel for the disabled extension")
    verify_content_script(browser, frame, server, "three", enabled=False)
    verify_disabled_attribution(browser, frame, extension_id, checks)
    listing = browser.open_manager(frame, MANAGER)
    disabled = manage("Disabled", listing)
    _, rows = browser.rows(disabled)
    if OPTIONS in rows or POPUP in rows:
        raise SmokeFailure("A disabled extension still offered a panel action")
    checks.append("Disabling closed both panels and hid the actions in the keyboard picker and manager")

    browser.choose(disabled, "Enable extension…")
    browser.confirm(frame, "Enable this extension?", (NAME, f"Extension ID\n{extension_id}"))
    browser.choose(manage("Enabled", browser.owned_dialog(frame, MANAGER)), POPUP)
    popup = browser.panel_ready(frame, "Extension action")
    verify_content_script(browser, frame, server, "four", enabled=True)
    browser.choose(manage("Enabled", browser.open_manager(frame, MANAGER)), "Remove extension…")
    browser.confirm(frame, "Remove this extension?", (NAME, f"Extension ID\n{extension_id}"))
    empty = browser.owned_dialog(frame, EMPTY)
    browser.wait("the action panel to close on removal", lambda: not browser.owns(popup))
    if any(DISPLAY_NAME in row for row in browser.rows(empty)[1]):
        raise SmokeFailure("The removed extension still appears in the manager")
    checks.append("Removing the re-enabled fixture closed its action panel and cleared its row")
    browser.close_dialog(empty)
    verify_content_script(browser, frame, server, "one", enabled=False)
    checks.append("The reviewed MV3 content script ran on fresh loopback pages after install and re-enable. "
                  "Fresh loads skipped the script before install, after disable, and after removal.")


def verify_ads(browser, server, checks):
    frame = browser.first_frame()
    browser.wait("address control", lambda: browser.address(frame))
    for before, after in [("Off", "On"), ("On", "Off")]:
        tracker_preset_live.TrackerBrowser.check_phase(browser, frame, server, before.lower(), {})
        menu = browser.open_manager(frame, MANAGER)
        browser.choose(menu, f"Block ads  ·  {before}")
        browser.wait("ad switch menu closed", lambda: not browser.owns(menu))
        menu = browser.open_manager(frame, MANAGER)
        if f"Block ads  ·  {after}" not in browser.rows(menu)[1]:
            raise SmokeFailure("Ad blocking switch did not change")
        browser.close_dialog(menu)
    checks.append("Ad hosts loaded with the switch off and were blocked for images and shared workers with it on")


def run(exe, out, checks):
    with disposable_workspace() as workspace, loopback_fixture() as server:
        folder = workspace / "fixture"
        profile = workspace / "data"
        make_extension(folder, server.server_port)
        setup = out / "setup"
        setup.mkdir()
        enable_extensions(exe, profile, setup, server.server_port)
        browser = PanelBrowser(exe, profile, out, server.server_port)
        try:
            verify(browser, folder, server, checks)
        finally:
            browser.cleanup()
        with tracker_preset_live.fixture("ads.doubleclick.net") as ads:
            ad_out = out / "ads"
            ad_out.mkdir()
            browser = PanelBrowser(exe, profile, ad_out, ads.server_port)
            try:
                verify_ads(browser, ads, checks)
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
