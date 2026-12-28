"""Verify Astra's mouse Back/Forward and Home buttons on loopback pages."""

import argparse
from contextlib import closing
import ctypes
from ctypes import wintypes
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import time
from unittest.mock import patch

from smoke import Smoke, SmokeFailure, bind, loopback_fixture, win_error
from tabflows import MK_LBUTTON, WM_LBUTTONDOWN, WM_LBUTTONUP, mouse_coordinates


WM_XBUTTONDOWN = 0x020B
WM_XBUTTONUP = 0x020C
WM_APPCOMMAND = 0x0319
FAPPCOMMAND_MOUSE = 0x8000
XBUTTON1, XBUTTON2 = 1, 2
MK_XBUTTON1, MK_XBUTTON2 = 0x0020, 0x0040
APPCOMMAND_BROWSER_BACKWARD, APPCOMMAND_BROWSER_FORWARD = 1, 2


def seed_home_page(root, url):
    # Seed a v1 backup with only the homepage. Astra reads this JSON state
    # into its regular session database when it opens the empty profile.
    directory = root / "profiles" / "Default"
    (directory / "WebView2").mkdir(parents=True)
    (root / ".astra-data-v1").touch()
    (directory / ".astra-profile-v1").touch()
    with closing(sqlite3.connect(directory / "session-backups.sqlite3")) as db, db:
        db.execute("PRAGMA user_version = 1")
        db.execute(
            "CREATE TABLE snapshots (id INTEGER PRIMARY KEY, payload TEXT NOT NULL)"
        )
        db.execute(
            "INSERT INTO snapshots VALUES (1, ?)",
            (json.dumps({"settings": {"home": url}}),),
        )


def home_button(browser, frame):
    browser.require_owned(frame)
    user32 = ctypes.WinDLL("user32.dll", use_last_error=True)
    dpi = bind(user32, "GetDpiForWindow", wintypes.UINT, wintypes.HWND)(frame)
    if not dpi:
        raise win_error("GetDpiForWindow")
    get_client_rect = bind(
        user32,
        "GetClientRect",
        wintypes.BOOL,
        wintypes.HWND,
        ctypes.POINTER(wintypes.RECT),
    )
    rect = wintypes.RECT()
    if not get_client_rect(frame, ctypes.byref(rect)):
        raise win_error("GetClientRect")

    def pixels(dip):
        return (dip * dpi + 48) // 96

    # Home is the fourth leading button on the default horizontal toolbar.
    if rect.right < pixels(610):
        raise SmokeFailure("The client area is too narrow to show the Home button")
    side = pixels(34)
    x = pixels(8) + 3 * (side + pixels(2)) + side // 2
    y = pixels(40) + pixels(46) // 2
    where = mouse_coordinates((x, y))
    browser.post(frame, WM_LBUTTONDOWN, MK_LBUTTON, where)
    browser.post(frame, WM_LBUTTONUP, 0, where)
    return [x, y]


def run(smoke, evidence):
    env = {
        key: value
        for key, value in os.environ.items()
        if not key.upper().startswith("WEBVIEW2_")
    }
    env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = (
        "--disable-background-networking "
        f"--proxy-server=http://127.0.0.1:{smoke.server.server_port}"
    )
    with patch.dict(os.environ, env, clear=True):
        smoke.start(restore=False)
    (frame,) = smoke.wait(
        "one Astra frame with a native edit", lambda: smoke.window_count(1)
    )
    smoke.blank_tab(frame)
    smoke.navigate(frame, "one")
    smoke.navigate(frame, "two")
    browser = smoke.browser

    def observe(action, page, before, **details):
        smoke.page(frame, page, before)
        title, address = browser.state(frame)
        evidence.append(
            {
                "action": action,
                "title": title,
                "address": address,
                "ready_beacons_before": before,
                "ready_beacons_after": smoke.server.beacons(page),
                **details,
            }
        )

    for page, command, action in (
        ("one", APPCOMMAND_BROWSER_BACKWARD, "Back"),
        ("two", APPCOMMAND_BROWSER_FORWARD, "Forward"),
    ):
        before = smoke.server.beacons(page)
        packed = ctypes.c_int32((FAPPCOMMAND_MOUSE | command) << 16).value
        browser.post(frame, WM_APPCOMMAND, frame, packed)
        observe(
            action,
            page,
            before,
            message="WM_APPCOMMAND",
            device="mouse",
            command=command,
        )
    smoke.passed(
        "Mouse app commands went Back and Forward through the rendered fixture history"
    )

    for page, button, key_state, action in (
        ("one", XBUTTON1, MK_XBUTTON1, "Back"),
        ("two", XBUTTON2, MK_XBUTTON2, "Forward"),
    ):
        before = smoke.server.beacons(page)
        browser.post(frame, WM_XBUTTONDOWN, (button << 16) | key_state)
        browser.post(frame, WM_XBUTTONUP, button << 16)
        observe(action, page, before, message="WM_XBUTTONUP", button=button)
    smoke.passed(
        "The two side mouse buttons went Back and Forward through the rendered fixture history"
    )

    if smoke.server.beacons("three"):
        raise SmokeFailure("The homepage rendered before the Home button was clicked")
    point = home_button(browser, frame)
    observe("Home", "three", 0, message="WM_LBUTTONUP", client_point=point)
    smoke.passed("The toolbar Home button opened the configured loopback homepage")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=Path("out/navigation-buttons"))
    parser.add_argument("--timeout", type=float, default=8)
    args = parser.parse_args()
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    if sys.platform != "win32" or not args.exe.is_file():
        parser.error("Provide an existing Windows Astra executable")
    if not 0 < args.timeout < float("inf"):
        parser.error("--timeout must be finite and positive")
    args.out.mkdir(parents=True, exist_ok=True)

    started = time.monotonic()
    with args.exe.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    evidence = []
    checks = []
    failure = None
    try:
        with (
            tempfile.TemporaryDirectory(prefix="astra-navigation-") as profile,
            loopback_fixture() as server,
        ):
            profile = Path(profile).resolve()
            smoke = Smoke(args, profile, server)
            checks = smoke.checks
            try:
                seed_home_page(profile, server.url("three"))
                run(smoke, evidence)
            finally:
                if smoke.browser:
                    smoke.browser.cleanup()
    except (OSError, SmokeFailure, sqlite3.Error, subprocess.SubprocessError) as error:
        failure = str(error)
        print(f"FAIL  {failure}", file=sys.stderr)

    report = {
        "executable": str(args.exe),
        "sha256": digest,
        "status": "failed" if failure else "passed",
        "seconds": round(time.monotonic() - started, 3),
        "checks": checks,
        "evidence": evidence,
        "failure": failure,
    }
    (args.out / "results.json").write_text(
        json.dumps(report, indent=2) + "\n", encoding="utf-8"
    )
    return int(failure is not None)


if __name__ == "__main__":
    sys.exit(main())
