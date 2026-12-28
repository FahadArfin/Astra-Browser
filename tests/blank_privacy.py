"""Verify Astra can clear browsing data from its native new-tab page."""

import argparse
from contextlib import closing
import hashlib
import json
import ctypes
from ctypes import wintypes
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile

from features import FeatureRun, GW_OWNER, IDOK, WM_COMMAND
from smoke import (
    Browser,
    SmokeFailure,
    VK_CONTROL,
    VK_SHIFT,
    WM_CLOSE,
    WM_GETTEXT,
    bind,
)


VK_DELETE = 0x2E
VK_MENU = 0x12
IDCANCEL = 2
BLANK = ("New tab \u2014 Astra", "")
PROMPT = "Clear browsing data"
SUCCESS = "History, cached files, site data and session backups were cleared."


class BlankPrivacy(FeatureRun):
    def __init__(self, args, profile):
        super().__init__(args, None, profile)
        user32 = ctypes.WinDLL("user32", use_last_error=True)
        self.get_item = bind(
            user32, "GetDlgItem", wintypes.HWND, wintypes.HWND, ctypes.c_int
        )

    def dialog(self, name):
        hwnd = super().dialog(name)
        if (
            self.class_name(hwnd) != "#32770"
            or self.get_window(hwnd, GW_OWNER) != self.frame
        ):
            raise SmokeFailure(
                f"{name!r} is not a native modal owned by the test frame"
            )
        return hwnd

    def text(self, control):
        value = ctypes.create_unicode_buffer(2048)
        self.browser.send(control, WM_GETTEXT, len(value), value)
        return value.value

    def choose(self, dialog, button_id, label):
        self.browser.require_owned(dialog)
        button = self.get_item(dialog, button_id)
        if not button or self.text(button) != label:
            raise SmokeFailure(
                f"Missing the {label!r} button in {self.title(dialog)!r}"
            )
        self.browser.post(dialog, WM_COMMAND, button_id, button)
        self.wait(
            f"{label!r} to dismiss its dialog", lambda: dialog not in self.windows()
        )

    def open_confirmation(self):
        edit = self.browser.address(self.frame)
        if not edit:
            raise SmokeFailure("The native new-tab address control disappeared")
        for modifier in (VK_CONTROL, VK_SHIFT, VK_MENU):
            self.browser.stroke(edit, modifier, False)
        self.browser.key(edit, VK_DELETE, VK_CONTROL, VK_SHIFT)
        dialog = self.dialog(PROMPT)
        message = self.text(self.child(dialog, "Edit"))
        if "Clear this profile's history" not in message:
            raise SmokeFailure(f"Unexpected clear-data confirmation text: {message!r}")
        return dialog

    def run(self):
        self.browser = Browser(
            self.native, self.args.exe, self.profile, self.args.out, restore=False
        )
        try:
            self.frame = self.wait("the native browser frame", self.first_frame)
            self.wait(
                "a blank new tab", lambda: self.browser.state(self.frame) == BLANK
            )

            self.choose(self.open_confirmation(), IDCANCEL, "No")
            self.wait(
                "the blank new tab after cancellation",
                lambda: self.browser.state(self.frame) == BLANK,
            )
            data = self.profile / "profiles" / "Default"
            if self.webview_child(self.profile) or next(
                (data / "WebView2").iterdir(), None
            ):
                raise SmokeFailure("Cancelling on the blank new tab started WebView2")
            if self.windows() != [self.frame]:
                raise SmokeFailure("Cancelling left an unexpected dialog open")
            print(
                "PASS  No dismissed the confirmation without starting WebView2",
                flush=True,
            )

            self.choose(self.open_confirmation(), IDOK, "Yes")
            success = self.dialog("Privacy")
            message = self.text(self.child(success, "Edit"))
            if SUCCESS not in message:
                raise SmokeFailure(f"Unexpected clear-data result: {message!r}")
            self.choose(success, IDOK, "Close")
            self.wait(
                "the blank new tab after confirming",
                lambda: self.browser.state(self.frame) == BLANK,
            )
            print("PASS  Yes cleared browsing data from the blank new tab", flush=True)

            self.browser.post(self.frame, WM_CLOSE)
            if code := self.browser.process.wait(timeout=self.args.timeout):
                raise SmokeFailure(f"Astra exited with code {code}")
            db = data / "session.sqlite3"
            with closing(sqlite3.connect(db.as_uri() + "?mode=ro", uri=True)) as conn:
                if conn.execute(
                    "SELECT dirty FROM run_state WHERE id = 1"
                ).fetchone() != (0,):
                    raise SmokeFailure(
                        "Astra did not mark the disposable session closed"
                    )
            print("PASS  Astra closed its disposable session cleanly", flush=True)
        finally:
            try:
                self.dismiss_dialogs()
            finally:
                self.browser.cleanup()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=Path("out/blank-privacy"))
    parser.add_argument("--timeout", type=float, default=20)
    args = parser.parse_args()
    if sys.platform != "win32":
        parser.error("the Astra Win32 privacy test requires Windows")
    if not 0 < args.timeout < float("inf"):
        parser.error("--timeout must be a finite positive number")
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    if not args.exe.is_file():
        parser.error(f"Astra executable does not exist at {args.exe}")
    args.out.mkdir(parents=True, exist_ok=True)
    try:
        with tempfile.TemporaryDirectory(
            prefix="astra-blank-privacy-", ignore_cleanup_errors=True
        ) as root:
            BlankPrivacy(args, Path(root).resolve()).run()
    except (OSError, SmokeFailure, sqlite3.Error, subprocess.SubprocessError) as error:
        print(f"FAIL  {error}", file=sys.stderr)
        return 1
    report = {
        "sha256": hashlib.sha256(args.exe.read_bytes()).hexdigest(),
        "status": "passed",
        "checks": [
            "Cancellation kept WebView2 uninitialized",
            "Confirmed clearing browser data from a native blank tab",
            "Clean SQLite shutdown",
        ],
    }
    (args.out / "results.json").write_text(
        json.dumps(report, indent=2) + "\n", encoding="utf-8"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
