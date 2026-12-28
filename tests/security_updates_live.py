"""Exercise Astra's native update information on a disposable Windows desktop.

    python -B tests/isolated_checks.py --exe target/release/astra.exe \
        --out out/security-updates security_updates_live

The only navigation initiated is to a loopback fixture. Update actions are
inspected via their owned controls and never invoked.
"""

import argparse
from contextlib import contextmanager
import ctypes
from ctypes import wintypes
import json
from pathlib import Path
import re
import subprocess
import sys
import time

from features import FeatureRun, GW_OWNER, powershell
from isolated_checks import check_desktop
from msaa_live import require
from private import ProfileBrowser
from smoke import SmokeFailure, WM_GETTEXT, bind, loopback_fixture
from msaa_live import click_main_menu
from wizard import WM_CHAR, disposable_workspace


ABOUT = "About Astra and updates"
LOCAL_ONLY = "This check reads local versions only."
RESTART = "WebView2 has a new version available."
STABLE_VERSION = re.compile(r"[0-9]+(?:\.[0-9]+){3}")
RELEASE_LINKS = {
    100: "Open Microsoft WebView2 updates",
    101: "Open Astra releases on GitHub",
    102: "Open releases for optional WebRust2",
}
CHECK_ID = 103
CHECK_ACTION = "Check for Astra updates"
CHECK_DISCLOSURE = "Choosing “Check for Astra updates” requests public release metadata from GitHub."
EXIT_ID = 104
EXIT_ACTION = "Close this Astra session"
RESTART_ID = 105
RESTART_ACTION = "Restart this Astra profile"
ASTRA_VERSION = re.compile(r"\bAstra Browser [0-9]+\.[0-9]+\.[0-9]+\b")
COMMAND_LINK_ID = re.compile(r"CommandLink_([0-9]+)")


class UpdateRun(FeatureRun):
    def __init__(self, args, fixture, profile):
        super().__init__(args, fixture, profile)
        user = ctypes.WinDLL("user32", use_last_error=True)
        self.enum_children = bind(user, "EnumChildWindows", wintypes.BOOL,
                                  wintypes.HWND, self.native.enumerator, wintypes.LPARAM)
        self.control_id = bind(user, "GetDlgCtrlID", ctypes.c_int, wintypes.HWND)
        self.enabled = bind(user, "IsWindowEnabled", wintypes.BOOL, wintypes.HWND)

    @contextmanager
    def start(self, private=False):
        profile_name = "Private Update Fixture" if private else "Regular Update Fixture"
        self.browser = ProfileBrowser(self.native, self.args.exe, self.profile,
                                      profile_name, private, None)
        try:
            self.frame = self.wait("Astra's start-page frame", self.first_frame)
            suffix = " Private" if private else ""
            self.wait("the blank Astra start page", lambda: self.browser.state(self.frame)
                      == (f"New tab — Astra{suffix}", ""))
            yield
        finally:
            self.dismiss_dialogs()
            self.browser.cleanup()
        require(self.browser.process.poll() == 0, "The disposable Astra process failed to exit cleanly")

    def controls(self, dialog):
        children = []

        @self.native.enumerator
        def collect(hwnd, _):
            if self.browser.owns(hwnd) and self.native.visible(hwnd):
                children.append(hwnd)
            return True

        self.browser.require_owned(dialog)
        self.enum_children(dialog, collect, 0)
        actions = {
            **RELEASE_LINKS,
            CHECK_ID: CHECK_ACTION,
            106: "Turn on automatic downloads",
            EXIT_ID: EXIT_ACTION,
            RESTART_ID: RESTART_ACTION,
        }
        controls = {}
        text = []
        for child in children:
            value = ctypes.create_unicode_buffer(4096)
            self.browser.send(child, WM_GETTEXT, len(value), value)
            caption = value.value or self.title(child)
            if caption:
                text.append(caption)
            control = self.control_id(child)
            if control in actions and self.class_name(child) == "Button":
                controls[control] = (caption, bool(self.enabled(child)))
        joined = "\n".join(text)
        if LOCAL_ONLY in joined and RELEASE_LINKS.keys() <= controls.keys():
            return joined, controls
        # Themed TaskDialog command links may have zero Win32 control IDs.
        # DirectUI exposes their configured IDs as CommandLink_<id> panes.
        self.browser.require_owned(dialog)
        script = """
$ErrorActionPreference = "Stop"
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$root = [System.Windows.Automation.AutomationElement]::FromHandle([IntPtr]__DIALOG__)
if ($root.Current.ProcessId -ne __OWNER__ -or $root.Current.Name -ne "About Astra and updates") {
    throw "The update dialog changed owner or title."
}
$items = $root.FindAll([Windows.Automation.TreeScope]::Descendants, [Windows.Automation.Condition]::TrueCondition)
$found = @(foreach ($element in $items) {
    $info = $element.Current
    if ($info.ProcessId -eq __OWNER__ -and !$info.IsOffscreen -and $info.Name) {
        @{id=$info.AutomationId; text=$info.Name; enabled=$info.IsEnabled; role=$info.ControlType.ProgrammaticName}
    }
})
ConvertTo-Json -Compress -InputObject $found
"""
        observed = json.loads(powershell(script.replace("__DIALOG__", str(dialog))
                                         .replace("__OWNER__", str(self.browser.process.pid))))
        self.browser.require_owned(dialog)
        for entry in observed:
            value = entry["text"]
            if value not in text:
                text.append(value)
            identifier = entry["id"] or ""
            command_link = COMMAND_LINK_ID.fullmatch(identifier)
            if command_link and entry["role"] in ("ControlType.Pane", "ControlType.Button"):
                identifier = command_link[1]
            elif entry["role"] != "ControlType.Button" or not identifier.isdecimal():
                continue
            control = int(identifier)
            if control not in actions:
                continue
            label = value.replace("&", "").strip()
            state = (label, entry["enabled"])
            require(control not in controls or controls[control] == state,
                    f"Conflicting descriptions of About action {control}: {controls.get(control)!r}, {state!r}")
            controls[control] = state
        return "\n".join(text), controls

    def ready_controls(self, dialog):
        # The task dialog can be visible before its child controls are populated.
        deadline = time.monotonic() + self.args.timeout
        while True:
            text, controls = self.controls(dialog)
            if (LOCAL_ONLY in text and ASTRA_VERSION.search(text)
                    and RELEASE_LINKS.keys() <= controls.keys()):
                return text, controls
            if time.monotonic() >= deadline:
                raise SmokeFailure(f"About did not identify this Astra build and its local WebView2 check. "
                                   f"Read controls {controls!r} and text {text!r}")
            time.sleep(0.15)

    def about(self, *, active=False, private=False):
        click_main_menu(self.browser, self.frame)
        popup = self.wait("Astra's native main menu", lambda: next(
            (hwnd for hwnd in self.windows() if self.class_name(hwnd) == "#32768"), None))
        self.browser.post(popup, WM_CHAR, ord("a"), 1)
        dialog = self.dialog(ABOUT)
        require(self.class_name(dialog) == "#32770" and self.get_window(dialog, GW_OWNER) == self.frame,
                "About must be a native dialog owned by the tested Astra frame")
        try:
            text, controls = self.ready_controls(dialog)
            require("Install Astra releases manually." in text, "About omitted manual installation guidance")
            restart = RESTART in text
            expected = {control: (label, True) for control, label in RELEASE_LINKS.items()}
            if not private:
                expected[CHECK_ID] = (CHECK_ACTION, True)
                expected[106] = ("Turn on automatic downloads", True)
            if restart:
                expected[EXIT_ID] = (EXIT_ACTION, True)
                if not private:
                    expected[RESTART_ID] = (RESTART_ACTION, True)
                    require("saves the session and reopens it." in text,
                            "About did not explain profile restoration on restart")
            require(controls == expected and (CHECK_DISCLOSURE in text) == (not private),
                    f"Unexpected About release actions or disclosure for private={private}: {controls!r}")
            require(not private or CHECK_ACTION not in text, "Private About exposed an online check action")

            running = self.version_line(text, "Running")
            installed = self.version_line(text, "Installed")
            require(STABLE_VERSION.fullmatch(installed), f"Missing installed Evergreen version: {installed!r}")
            if active:
                require(STABLE_VERSION.fullmatch(running), f"Missing running WebView2 version: {running!r}")
                installed_version = tuple(map(int, installed.split(".")))
                running_version = tuple(map(int, running.split(".")))
                require(installed_version <= running_version or restart,
                        "A newer installed WebView2 version did not trigger restart guidance")
                if restart:
                    require("Close all Astra windows" in text and "Private tabs will be lost." in text
                            and "exits only this profile or private session." in text,
                            "Restart guidance did not explain which windows and tabs are affected")
                else:
                    require("Live WebView2 update notices are active." in text
                            or "Live runtime update notices are unavailable." in text,
                            "About did not report whether live WebView2 notices are active")
            else:
                require(running == "Inactive" and "WebView2 is inactive." in text and not restart,
                        "The blank start page reported an active runtime or pending restart")
            return {"running": running, "installed": installed, "restart": restart,
                    "online_check_action": CHECK_ID in controls, "session_exit_action": EXIT_ID in controls,
                    "session_restart_action": RESTART_ID in controls}
        finally:
            self.close_dialog(dialog)

    @staticmethod
    def version_line(text, key):
        match = re.search(rf"^{key} WebView2[^\S\r\n]+([^\r\n]+)", text, re.MULTILINE)
        require(match, f"About did not report the {key.lower()} WebView2 version")
        return match[1].strip()

    def run(self, checks):
        for private, kind in [(False, "regular"), (True, "private")]:
            with self.start(private=private):
                checks[f"{kind}_start_page"] = self.about(private=private)
                print(f"Verified {kind} About with WebView2 inactive", flush=True)
                url = self.fixture.url("one")
                before = self.fixture.beacons("one")
                self.browser.navigate(self.frame, url)
                title = "Astra Fixture One — Astra" + (" Private" if private else "")
                self.wait("the local WebView2 document", lambda: self.fixture.beacons("one") > before
                          and self.browser.state(self.frame) == (title, url))
                checks[f"{kind}_loaded_page"] = self.about(active=True, private=private)
                print(f"Verified {kind} About with WebView2 active", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    if not args.exe.is_file() or args.exe.name.lower() != "astra.exe":
        parser.error("Provide an Astra executable")
    check_desktop()
    args.timeout = 5
    args.out.mkdir(parents=True, exist_ok=True)
    result = {"checks": {}}
    try:
        with disposable_workspace() as profile, loopback_fixture() as fixture:
            UpdateRun(args, fixture, profile).run(result["checks"])
        result["status"] = "passed"
    except (OSError, SmokeFailure, subprocess.SubprocessError) as error:
        result.update(status="failed", failure=str(error))
    rendered = json.dumps(result, indent=2)
    (args.out / "results.json").write_text(rendered + "\n", encoding="utf-8")
    print(rendered, flush=True)
    return int(result["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
