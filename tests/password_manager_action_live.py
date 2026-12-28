"""Verify the password manager picker with disposable, reviewed local MV3 fixtures."""

import argparse
import hashlib
import json
from pathlib import Path
import re
import sqlite3
import subprocess
import sys

from extension_panel_live import (
    EMPTY, INSTALL, INSTALL_TITLE, MANAGER, PanelBrowser, enable_extensions,
)
from isolated_checks import check_desktop
from smoke import SmokeFailure, loopback_fixture
from wizard import WM_CHAR, WM_CONTEXTMENU, disposable_workspace


PASSWORD_NAME = "Astra Fixture Password Manager"
OTHER_NAME = "Astra Unrelated Popup Fixture"
PROFILE_TOOLS = "Passwords and autofill"
ACTION = "Open password manager extension…"
PICKER = "Open password manager extension"
NO_ACTIONS = "No password manager actions available"


def fixture(folder, name):
    folder.mkdir()
    manifest = {
        "manifest_version": 3,
        "name": name,
        "version": "1.0",
        "action": {"default_popup": "popup.html"},
    }
    (folder / "manifest.json").write_text(json.dumps(manifest), encoding="utf-8")
    (folder / "popup.html").write_text(
        '<!doctype html><meta charset="utf-8"><title>Local fixture</title>', encoding="utf-8"
    )


def open_picker(browser, frame, expected=PICKER):
    def menu(exclude=None):
        return next((hwnd for hwnd in browser.owned_windows()
                     if hwnd != exclude and browser.class_of(hwnd) == "#32768"), None)

    browser.post(frame, WM_CONTEXTMENU, frame, -1)
    main = browser.wait("Astra's main menu", menu)
    browser.post(main, WM_CHAR, ord("o"), 1)  # T&ools
    tools = browser.wait("Astra's Tools submenu", lambda: menu(main))
    browser.post(tools, WM_CHAR, ord("w"), 1)  # Pass&words and autofill
    browser.choose(browser.owned_dialog(frame, PROFILE_TOOLS), ACTION)
    return browser.owned_dialog(frame, expected)


def install(browser, frame, folder, name, existing):
    listing = browser.open_manager(frame, MANAGER if existing else EMPTY)
    browser.choose(listing, INSTALL)
    browser.choose_folder(frame, folder)
    browser.confirm(frame, INSTALL_TITLE, (str(folder), name, "Version 1.0 (Manifest V3)"))
    browser.close_dialog(browser.owned_dialog(frame, f"Manage {name} · Enabled"))
    browser.close_dialog(browser.owned_dialog(frame, MANAGER))


def extension_ids(browser, frame, name):
    listing = browser.open_manager(frame, MANAGER)
    rows = browser.rows(listing)[1]
    browser.close_dialog(listing)
    pattern = re.compile(rf"{re.escape(name)}  ·  Enabled  ·  ([a-p]{{32}})")
    return sorted(match[1] for row in rows if (match := pattern.fullmatch(row)))


def verify_panel_id(browser, frame, selected, excluded):
    manager, inventory = browser.open_task_inventory(frame)
    rows = browser.rows(inventory)[1]
    browser.close_dialog(inventory)
    browser.close_dialog(manager)
    matched = [row for row in rows if re.search(r"\b[1-9]\d* matching renderers?\b", row)]
    if not any(row.endswith(f" · {selected}") for row in matched):
        raise SmokeFailure("The opened popup did not produce a frame for the selected ID")
    if any(row.endswith(f" · {extension_id}") for row in matched for extension_id in excluded):
        raise SmokeFailure("An excluded fixture produced an extension frame")


def ready_panel(browser, frame):
    title = f"Extension action · \u2068{PASSWORD_NAME}\u2069 · Astra"
    panels = browser.panels(frame)
    if len(panels) > 1:
        raise SmokeFailure("The selection opened extra panels")
    for panel in panels:
        if browser.caption(panel) != title:
            raise SmokeFailure("The selection opened an unexpected panel")
        for child in browser.owned_windows(panel):
            if browser.get_parent(child) != panel or browser.class_of(child).lower() != "static":
                continue
            status = browser.edit_text(child)
            if status.startswith("Could not open this extension page."):
                raise SmokeFailure(status)
            if not status:
                return panel
    return None


def verify(browser, frame, folders, url, checks):
    browser.wait("browser address control", lambda: browser.address(frame))
    browser.close_dialog(open_picker(browser, frame, NO_ACTIONS))
    install(browser, frame, folders[0], OTHER_NAME, existing=False)
    browser.close_dialog(open_picker(browser, frame, NO_ACTIONS))
    checks.append("With no password manager installed, an unrelated reviewed popup stayed out of the picker.")

    install(browser, frame, folders[1], PASSWORD_NAME, existing=True)
    install(browser, frame, folders[2], PASSWORD_NAME, existing=True)
    password_ids = extension_ids(browser, frame, PASSWORD_NAME)
    unrelated_ids = extension_ids(browser, frame, OTHER_NAME)
    if len(password_ids) != 2 or len(unrelated_ids) != 1 or len(set(password_ids + unrelated_ids)) != 3:
        raise SmokeFailure("The disposable profile did not contain three distinct fixture IDs")
    generic_picker = browser.popup_shortcut(frame)
    generic_rows = browser.rows(generic_picker)[1]
    browser.close_dialog(generic_picker)
    expected = [f"{PASSWORD_NAME}  ·  {extension_id}" for extension_id in password_ids]
    if sorted(generic_rows) != sorted(expected + [f"{OTHER_NAME}  ·  {unrelated_ids[0]}"]):
        raise SmokeFailure("The general action picker lost an enabled reviewed fixture")

    start = browser.state(frame)
    browser.choose(open_picker(browser, frame), expected[0])
    panel = browser.wait("password manager opened from Start", lambda: ready_panel(browser, frame))
    if browser.state(frame) != start:
        raise SmokeFailure("Opening the action from Start changed the current tab")
    browser.close_dialog(panel)
    checks.append("The reviewed action opened from Start while preserving the browser tab.")

    browser.navigate(frame, url)
    source = ("Astra Fixture One — Astra", url)
    browser.wait("loopback fixture tab", lambda: browser.state(frame) == source)
    picker = open_picker(browser, frame)
    if browser.rows(picker)[1] != expected:
        raise SmokeFailure("The password manager picker omitted a candidate or included another popup")
    browser.close_dialog(picker)
    if browser.panels(frame) or browser.state(frame) != source:
        raise SmokeFailure("Canceling the password manager picker changed the browser window")

    browser.choose(open_picker(browser, frame), expected[1])
    panel = browser.wait("verified password manager action panel", lambda: ready_panel(browser, frame))
    if browser.state(frame) != source:
        raise SmokeFailure("Opening the selected action changed the current tab")
    verify_panel_id(browser, frame, password_ids[1], [password_ids[0], unrelated_ids[0]])
    browser.close_dialog(panel)
    checks.append("The scoped picker listed both same-name candidates by exact ID and launched the selected fixture's frame.")

    listing = browser.open_manager(frame, MANAGER)
    browser.choose(listing, f"{PASSWORD_NAME}  ·  Enabled  ·  {password_ids[1]}")
    browser.choose(browser.owned_dialog(frame, f"Manage {PASSWORD_NAME} · Enabled"), "Disable")
    browser.close_dialog(browser.owned_dialog(frame, MANAGER))
    picker = open_picker(browser, frame)
    if browser.rows(picker)[1] != [expected[0]]:
        raise SmokeFailure("The disabled password manager was still selectable")
    browser.close_dialog(picker)
    checks.append("The disabled password manager no longer appeared and the other candidate remained available.")


def run(exe, out, checks):
    with disposable_workspace() as workspace, loopback_fixture() as server:
        folders = [workspace / suffix for suffix in ("unrelated", "first", "second")]
        for folder, name in zip(folders, [OTHER_NAME, PASSWORD_NAME, PASSWORD_NAME], strict=True):
            fixture(folder, name)
        profile = workspace / "data"
        setup = out / "setup"
        setup.mkdir()
        enable_extensions(exe, profile, setup, server.server_port)
        browser = PanelBrowser(exe, profile, out, server.server_port)
        try:
            verify(browser, browser.first_frame(), folders, server.url("one"), checks)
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
