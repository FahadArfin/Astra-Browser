"""Verify Astra's native address suggestions with a disposable profile."""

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
import time
from unittest.mock import patch

from wizard import disposable_workspace
from keyboard_nav import GuiThreadInfo, VK_ESCAPE
from smoke import (
    VK_CONTROL,
    VK_RETURN,
    WM_SETTEXT,
    Smoke,
    SmokeFailure,
    bind,
    loopback_fixture,
    win_error,
)


POPUP_CLASS = "Astra.NavigationSuggestions"
GW_OWNER = 4
VK_DOWN = 0x28
RECENT_QUERY = "vernal recall fixture"
EXPECTED_SEARCH = "https://www.bing.com/search?q=vernal+recall+fixture"


def seed_recent_search(root):
    # A previous provider keeps the recalled search distinguishable from both
    # the raw history URL and the fallback for the typed, incomplete query.
    directory = root / "profiles" / "Default"
    (directory / "WebView2").mkdir(parents=True)
    (root / ".astra-data-v1").touch()
    (directory / ".astra-profile-v1").touch()
    state = {
        "settings": {"search": "Bing"},
        "history": [
            {
                "url": "https://www.google.com/search?q=vernal+recall+fixture",
                "title": "Google Search",
                "folder": "",
                "timestamp": 1,
            }
        ],
    }
    with closing(sqlite3.connect(directory / "session-backups.sqlite3")) as db, db:
        db.execute("PRAGMA user_version = 1")
        db.execute(
            "CREATE TABLE snapshots (id INTEGER PRIMARY KEY, payload TEXT NOT NULL)"
        )
        db.execute("INSERT INTO snapshots VALUES (1, ?)", (json.dumps(state),))


class Omnibox:
    def __init__(self, smoke, frame):
        self.smoke = smoke
        self.browser = smoke.browser
        self.frame = frame
        self.edit = self.browser.address(frame)
        smoke.browser.require_owned(frame)
        self.thread = smoke.native.window_pid(frame, None)
        if not self.thread:
            raise win_error("GetWindowThreadProcessId")
        user32 = ctypes.WinDLL("user32.dll", use_last_error=True)
        self.focus_info = bind(
            user32,
            "GetGUIThreadInfo",
            wintypes.BOOL,
            wintypes.DWORD,
            ctypes.POINTER(GuiThreadInfo),
        )
        self.owner = bind(
            user32, "GetWindow", wintypes.HWND, wintypes.HWND, wintypes.UINT
        )

    def popup(self):
        native = self.smoke.native
        found = []

        @native.enumerator
        def visit(hwnd, unused):
            if (
                self.browser.owns(hwnd)
                and native.visible(hwnd)
                and self.owner(hwnd, GW_OWNER) == self.frame
            ):
                name = ctypes.create_unicode_buffer(128)
                native.class_name(hwnd, name, len(name))
                if name.value == POPUP_CLASS:
                    found.append(hwnd)
            return True

        if not native.enum_windows(visit, 0):
            raise win_error("EnumWindows")
        return found[0] if found else None

    def focused(self):
        self.browser.require_owned(self.edit)
        info = GuiThreadInfo(size=ctypes.sizeof(GuiThreadInfo))
        if not self.focus_info(self.thread, ctypes.byref(info)):
            raise win_error("GetGUIThreadInfo")
        return info.focus == self.edit

    def show(self, query):
        self.browser.key(self.frame, ord("L"), VK_CONTROL)
        self.smoke.wait("the native address edit to receive focus", self.focused)
        value = ctypes.create_unicode_buffer(query)
        if not self.browser.send(self.edit, WM_SETTEXT, 0, value):
            raise SmokeFailure("Astra's address edit rejected the suggestion query")
        popup = self.smoke.wait(f"a native dropdown for {query!r}", self.popup)
        self.browser.require_owned(popup)
        bounds = wintypes.RECT()
        if not self.smoke.native.window_rect(popup, ctypes.byref(bounds)):
            raise win_error("GetWindowRect")
        if bounds.right <= bounds.left or bounds.bottom <= bounds.top:
            raise SmokeFailure("The native dropdown has no visible area")
        if not self.focused():
            raise SmokeFailure("The native dropdown took focus from the address edit")
        return [bounds.left, bounds.top, bounds.right, bounds.bottom]

    def dismiss(self):
        self.browser.key(self.edit, VK_ESCAPE)
        self.smoke.wait("Escape to hide the native dropdown", lambda: not self.popup())

    def recall(self):
        self.dismiss()
        self.browser.key(self.edit, VK_DOWN, VK_CONTROL)
        self.smoke.wait("explicit local suggestions", self.popup)

    def choose_first(self):
        self.browser.key(self.edit, VK_DOWN)
        self.browser.key(self.edit, VK_RETURN)
        self.smoke.wait("Enter to hide the native dropdown", lambda: not self.popup())


def run(smoke, evidence):
    env = {
        key: value
        for key, value in os.environ.items()
        if not key.upper().startswith("WEBVIEW2_")
    }
    # The loopback HTTP server rejects external HTTPS proxy connections. A
    # search selection can exercise URL submission without contacting Bing.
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
    browser = smoke.browser
    browser.key(frame, ord("T"), VK_CONTROL)
    smoke.blank_tab(frame)
    smoke.navigate(frame, "two")
    smoke.navigate(frame, "three")
    omnibox = Omnibox(smoke, frame)

    # Both open tabs and all three visits match this prefix. The first open
    # tab outranks the newer history entries even though it was visited first.
    site_query = smoke.server.url("one").removeprefix("http://").removesuffix("one")
    bounds = omnibox.show(site_query)
    omnibox.dismiss()
    if browser.state(frame)[1] != site_query:
        raise SmokeFailure("Escape changed the text of the address edit")
    evidence.append({"query": site_query, "popup_bounds": bounds, "action": "Escape"})
    smoke.passed("Escape hid the native address dropdown and kept the typed text")

    for query, page, source in (
        (site_query.upper(), "one", "open-tab URL prefix"),
        ("Astra Fixture Two", "two", "browsing history title"),
    ):
        bounds = omnibox.show(query)
        omnibox.recall()
        before = smoke.server.beacons(page)
        omnibox.choose_first()
        smoke.page(frame, page, before)
        title, address = browser.state(frame)
        evidence.append(
            {
                "query": query,
                "source": source,
                "popup_bounds": bounds,
                "title": title,
                "address": address,
                "ready_beacons_before": before,
                "ready_beacons_after": smoke.server.beacons(page),
            }
        )
        smoke.passed(f"Down and Enter opened the loopback page matched by its {source}")

    query = RECENT_QUERY.removesuffix(" fixture")
    bounds = omnibox.show(query)
    omnibox.recall()
    omnibox.choose_first()
    smoke.wait(
        "the complete recent query to be submitted to the configured provider",
        lambda: browser.state(frame)[1] == EXPECTED_SEARCH,
    )
    evidence.append(
        {"query": query, "popup_bounds": bounds, "address": browser.state(frame)[1]}
    )
    smoke.passed("Selecting a recent search recalled its complete query through Bing")

    for domain, expected in (
        ("google.com", "https://www.google.com/search?q=astra+test"),
        ("youtube.com", "https://www.youtube.com/results?search_query=astra+test"),
    ):
        browser.key(frame, ord("T"), VK_CONTROL)
        smoke.blank_tab(frame)
        smoke.wait("new tab address focus", omnibox.focused)
        for ch in domain[:4]:
            browser.post(omnibox.edit, 0x102, ord(ch), 1)  # WM_CHAR
        smoke.wait("selected domain completion", lambda: browser.state(frame)[1] == domain)
        browser.key(omnibox.edit, 9)
        smoke.wait("empty scoped edit", lambda: omnibox.focused() and not browser.state(frame)[1])
        browser.key(omnibox.edit, VK_ESCAPE)
        smoke.wait("restore domain", lambda: browser.state(frame)[1] == domain)
        browser.key(omnibox.edit, 9)
        smoke.wait("Tab without popup", lambda: omnibox.focused() and not browser.state(frame)[1])
        for ch in "astra test":
            browser.post(omnibox.edit, 0x102, ord(ch), 1)
        smoke.wait("query", lambda: browser.state(frame)[1] == "astra test" and omnibox.popup())
        if not omnibox.focused() or not browser.send(omnibox.edit, 0xD4, 0, ctypes.c_int()) & 0xffff:
            raise SmokeFailure("Site search lost its address field or label margin")
        browser.key(omnibox.edit, VK_RETURN)
        smoke.wait("site search submission", lambda: browser.state(frame)[1] == expected)
        smoke.passed(f"{domain} completion, Tab, Escape and search URL")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=Path("out/local-suggestions"))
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
            disposable_workspace() as profile,
            loopback_fixture() as server,
        ):
            profile = Path(profile).resolve()
            seed_recent_search(profile)
            smoke = Smoke(args, profile, server)
            checks = smoke.checks
            try:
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
