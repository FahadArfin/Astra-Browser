"""Verify the password manager picker with reviewed local MV3 folders."""

import argparse
import ctypes
from ctypes import wintypes as w
import hashlib
import json
import os
from pathlib import Path
import re
import sqlite3
import subprocess
import sys

from extension_panel_live import (
    EMPTY, INSTALL, INSTALL_TITLE, MANAGER, PanelBrowser, enable_extensions,
)
from features import powershell
from isolated_checks import check_desktop
from smoke import SmokeFailure, VK_CONTROL, VK_SHIFT, loopback_fixture
from wheel_live import IsolatedWheel
from msaa_live import click_main_menu
from wizard import WM_CHAR, disposable_workspace


PASSWORD_NAME = "Astra Fixture Password Manager"
OTHER_NAME = "Astra Unrelated Popup Fixture"
PROFILE_TOOLS = "Passwords and autofill"
ACTION = "Open password manager extension…"
PICKER = "Open password manager extension"
NO_ACTIONS = "No password manager actions available"
PUBLISHER_NAME = "Bitwarden Password Manager"
PUBLISHER_VERSION = "2026.11.2"
PUBLISHER_MANIFEST = "27d71178a66500c3727bfb0d6f37bd6e150ca202f57c6b6a446d46ddd68a6630"
PICKER_SHORTCUTS = {"Translate": "Disabled", "OpenPasswordManagerExtension": "Ctrl+Shift+Y"}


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

    click_main_menu(browser, frame)
    main = browser.wait("Astra's main menu", menu)
    browser.post(main, WM_CHAR, ord("o"), 1)  # T&ools
    tools = browser.wait("Astra's Tools submenu", lambda: menu(main))
    browser.post(tools, WM_CHAR, ord("w"), 1)  # Pass&words and autofill
    browser.choose(browser.owned_dialog(frame, PROFILE_TOOLS), ACTION)
    return browser.owned_dialog(frame, expected)


def install(browser, frame, folder, name, existing, version="1.0"):
    listing = browser.open_manager(frame, MANAGER if existing else EMPTY)
    browser.choose(listing, INSTALL)
    browser.choose_folder(frame, folder)
    browser.confirm(frame, INSTALL_TITLE, (str(folder), name, f"Version {version} (Manifest V3)"))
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


def ready_panel(browser, frame, name=PASSWORD_NAME):
    title = f"Extension action · \u2068{name}\u2069 · Astra"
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


def shortcut_picker(browser, frame):
    browser.key(frame, ord("Y"), VK_CONTROL, VK_SHIFT)
    return browser.owned_dialog(frame, PICKER)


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
    browser.choose(shortcut_picker(browser, frame), expected[0])
    panel = browser.wait("password manager opened from Start", lambda: ready_panel(browser, frame))
    if browser.state(frame) != start:
        raise SmokeFailure("Opening the action from Start changed the current tab")
    browser.close_dialog(panel)
    checks.append("The configured password manager shortcut opened the reviewed action from Start and preserved the tab.")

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


def signed_out_control(browser, panel):
    browser.require_owned(panel)
    isolated = IsolatedWheel()
    bounds, origin = w.RECT(), w.POINT()
    if not (isolated.client_rect(panel, ctypes.byref(bounds))
            and isolated.to_screen(panel, ctypes.byref(origin))):
        raise SmokeFailure("Could not get the Bitwarden panel's client bounds")
    right, bottom = origin.x + bounds.right, origin.y + bounds.bottom
    roots = [(panel, "panel")]
    root_classes = {"Chrome_WidgetWin_0", "Chrome_RenderWidgetHostHWND",
                    "WebView2ContentIntAccessibleWindowClass"}

    @browser.native.enumerator
    def locate(hwnd, _):
        name = ctypes.create_unicode_buffer(64)
        if (browser.native.visible(hwnd) and browser.native.class_name(hwnd, name, len(name))
                and name.value in root_classes):
            roots.append((hwnd, name.value))
        return len(roots) < 8

    browser.enum_children(panel, locate, 0)
    for hwnd, _ in roots:
        isolated.window_thread(browser, hwnd)
    candidates = ",".join(f"@{{handle={hwnd}; class='{kind}'}}" for hwnd, kind in roots)
    try:
        result = json.loads(powershell(rf"""
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$roots = @({candidates})
$scope = [Windows.Automation.TreeScope]::Descendants
$kind = [Windows.Automation.AutomationElement]::ControlTypeProperty
$name = [Windows.Automation.AutomationElement]::NameProperty
$controls = [Windows.Automation.OrCondition]::new(
    [Windows.Automation.PropertyCondition]::new($kind, [Windows.Automation.ControlType]::Button),
    [Windows.Automation.PropertyCondition]::new($kind, [Windows.Automation.ControlType]::Hyperlink))
$documents = [Windows.Automation.PropertyCondition]::new($kind, [Windows.Automation.ControlType]::Document)
$defaultPrompt = [Windows.Automation.OrCondition]::new(
    [Windows.Automation.PropertyCondition]::new($name, "Make Bitwarden your browser's default password manager"),
    [Windows.Automation.PropertyCondition]::new($name, 'Make Bitwarden your default password manager'))
$entryLabels = @('Log in', 'Create account', 'Skip', 'Skip for now')
$deadline = [Diagnostics.Stopwatch]::StartNew()
do {{
    $diagnostics = @()
    foreach ($candidate in $roots) {{
        $sample = @{{ class=$candidate.class; documents=0; controls=0; entry=@() }}
        try {{
            $root = [Windows.Automation.AutomationElement]::FromHandle([IntPtr]$candidate.handle)
            $sample.documents = $root.FindAll($scope, $documents).Count
            if ($root.Current.ControlType -eq [Windows.Automation.ControlType]::Document) {{
                $sample.documents++
            }}
            $nodes = $root.FindAll($scope, $controls)
            $sample.controls = $nodes.Count
            foreach ($node in $nodes) {{
                $current = $node.Current
                $label = ([string]$current.Name).Trim()
                if ($entryLabels -notcontains $label) {{ continue }}
                $rect = $current.BoundingRectangle
                # A non-input desktop can report a laid-out WebView as offscreen.
                $laidOut = $rect.Width -gt 0 -and $rect.Height -gt 0 -and
                    $rect.Left -lt {right} -and $rect.Right -gt {origin.x} -and
                    $rect.Top -lt {bottom} -and $rect.Bottom -gt {origin.y}
                $sample.entry += @{{ label=$label; enabled=$current.IsEnabled; in_panel=$laidOut }}
                if (!$current.IsEnabled -or !$laidOut) {{ continue }}
                if ($label -like 'Skip*' -and !$root.FindFirst($scope, $defaultPrompt)) {{ continue }}
                ConvertTo-Json -Compress -InputObject @{{ control=$label; root=$candidate.class }}
                exit
            }}
        }} catch [Windows.Automation.ElementNotAvailableException] {{ $sample.unavailable = $true }}
        $diagnostics += $sample
    }}
    Start-Sleep -Milliseconds 100
}} while ($deadline.ElapsedMilliseconds -lt 4000)
ConvertTo-Json -Depth 5 -Compress -InputObject @{{ roots=$diagnostics }}
"""))
    except subprocess.CalledProcessError as error:
        raise SmokeFailure(f"The Bitwarden UI Automation check exited with code {error.returncode}") from error
    except json.JSONDecodeError as error:
        raise SmokeFailure("The Bitwarden UI Automation check returned an invalid observation") from error
    if "control" not in result:
        raise SmokeFailure(f"No laid-out Bitwarden signed-out entry was exposed to UI Automation. {result['roots']}")
    return result


def verify_publisher(browser, frame, folder, url, checks):
    with (folder / "manifest.json").open("rb") as stream:
        if hashlib.file_digest(stream, "sha256").hexdigest() != PUBLISHER_MANIFEST:
            raise SmokeFailure("Select the staged Bitwarden 2026.11.2 publisher package")
    browser.wait("browser address control", lambda: browser.address(frame))
    install(browser, frame, folder, PUBLISHER_NAME, existing=False, version=PUBLISHER_VERSION)
    installed = extension_ids(browser, frame, PUBLISHER_NAME)
    if len(installed) != 1:
        raise SmokeFailure("The disposable profile did not list exactly one Bitwarden extension")
    extension_id = installed[0]
    start = browser.state(frame)
    picker = shortcut_picker(browser, frame)
    choice = f"{PUBLISHER_NAME}  ·  {extension_id}"
    if browser.rows(picker)[1] != [choice]:
        raise SmokeFailure("The shortcut picker did not identify the installed Bitwarden extension")
    browser.choose(picker, choice)
    panel = browser.wait("Bitwarden action panel", lambda: ready_panel(browser, frame, PUBLISHER_NAME))
    if browser.state(frame) != start:
        raise SmokeFailure("The Bitwarden popup launch changed the browser tab")
    checks.append(f"The shortcut opened the reviewed Bitwarden {PUBLISHER_VERSION} panel "
                  "from Start and preserved the tab.")
    browser.close_dialog(panel)
    # Task Manager discovers extension frames through a live page controller.
    # The native Start page only borrows a controller until the popup starts.
    browser.navigate(frame, url)
    source = ("Astra Fixture One — Astra", url)
    browser.wait("loopback fixture tab", lambda: browser.state(frame) == source)
    browser.choose(shortcut_picker(browser, frame), choice)
    panel = browser.wait("Bitwarden action panel on the fixture tab",
                         lambda: ready_panel(browser, frame, PUBLISHER_NAME))
    if browser.state(frame) != source:
        raise SmokeFailure("Reopening Bitwarden changed the loopback fixture tab")
    verify_panel_id(browser, frame, extension_id, [])
    checks.append("Task Manager matched the reopened panel's renderer to the exact installed extension ID.")
    control = signed_out_control(browser, panel)
    browser.close_dialog(panel)
    checks.append(f"The publisher's signed-out {control['control']} control was enabled and laid out "
                  f"according to Windows UI Automation ({control['root']}).")


def run(exe, out, checks, publisher_folder):
    with disposable_workspace() as workspace, loopback_fixture() as server:
        if publisher_folder is None:
            folders = [workspace / suffix for suffix in ("unrelated", "first", "second")]
            for folder, name in zip(folders, [OTHER_NAME, PASSWORD_NAME, PASSWORD_NAME], strict=True):
                fixture(folder, name)
        profile = workspace / "data"
        setup = out / "setup"
        setup.mkdir()
        enable_extensions(exe, profile, setup, server.server_port, shortcuts=PICKER_SHORTCUTS)
        browser = PanelBrowser(exe, profile, out, server.server_port)
        try:
            frame = browser.first_frame()
            if publisher_folder is None:
                verify(browser, frame, folders, server.url("one"), checks)
            else:
                verify_publisher(browser, frame, publisher_folder, server.url("one"), checks)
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
    publisher = os.environ.get("ASTRA_TEST_BITWARDEN_FOLDER")
    publisher_folder = Path(publisher).resolve() if publisher else None
    if publisher_folder is not None:
        report["expected_publisher_manifest_sha256"] = PUBLISHER_MANIFEST
    try:
        run(exe, out, report["checks"], publisher_folder)
        report["status"] = "passed"
    except (OSError, SmokeFailure, sqlite3.Error, subprocess.SubprocessError) as error:
        report.update(status="failed", failure=str(error))
    result = json.dumps(report, indent=2)
    (out / "results.json").write_text(result + "\n", encoding="utf-8")
    print(result)
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
