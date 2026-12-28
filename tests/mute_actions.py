"""Verify Astra's native tab and site mute controls using silent loopback pages."""

import argparse
from contextlib import closing
import ctypes
from ctypes import wintypes
import hashlib
import json
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import time
from urllib.parse import urlsplit

from features import FeatureRun
from msaa_live import click_main_menu
from smoke import (
    SmokeFailure,
    VK_CONTROL,
    VK_SHIFT,
    WM_GETTEXT,
    bind,
    loopback_fixture,
    win_error,
)
from tabflows import (
    WM_CANCELMODE,
    WM_CHAR,
    WM_CONTEXTMENU,
    mouse_coordinates,
    tab_slots,
)


class MuteRun(FeatureRun):
    def wait(self, description, predicate):
        last_error = None
        while time.monotonic() < self.deadline:
            self.browser.ensure_running()
            try:
                if result := predicate():
                    return result
            except (OSError, sqlite3.OperationalError) as error:
                last_error = error
            time.sleep(0.02)
        detail = f" Last error: {last_error}." if last_error else ""
        raise SmokeFailure(f"Timed out waiting for {description}.{detail}")

    def popup(self, anchor, submenu=None):
        def menus():
            return [
                hwnd for hwnd in self.windows() if self.class_name(hwnd) == "#32768"
            ]

        if anchor is None:
            click_main_menu(self.browser, self.frame)
        else:
            self.browser.post(self.frame, WM_CONTEXTMENU, self.frame, anchor)
        main = self.wait("owned Astra menu", lambda: next(iter(menus()), None))
        if submenu is None:
            return main
        self.browser.post(main, WM_CHAR, ord(submenu), 1)
        return self.wait(
            "owned Page submenu",
            lambda: next((hwnd for hwnd in menus() if hwnd != main), None),
        )

    def tab_anchor(self):
        user = ctypes.WinDLL("user32", use_last_error=True)
        client_rect = bind(
            user,
            "GetClientRect",
            wintypes.BOOL,
            wintypes.HWND,
            ctypes.POINTER(wintypes.RECT),
        )
        dpi_for = bind(user, "GetDpiForWindow", wintypes.UINT, wintypes.HWND)
        to_screen = bind(
            user,
            "ClientToScreen",
            wintypes.BOOL,
            wintypes.HWND,
            ctypes.POINTER(wintypes.POINT),
        )
        self.browser.require_owned(self.frame)
        bounds = wintypes.RECT()
        dpi = dpi_for(self.frame)
        if not dpi or not client_rect(self.frame, ctypes.byref(bounds)):
            raise win_error("Read Astra tab strip dimensions")
        left, width, row = tab_slots(bounds.right - bounds.left, dpi, 1)[0]
        point = wintypes.POINT(left + width // 2, row)
        if not to_screen(self.frame, ctypes.byref(point)):
            raise win_error("ClientToScreen")
        return mouse_coordinates((point.x, point.y))

    def mute(self, anchor=None, submenu=None):
        menu = self.popup(anchor, submenu)
        self.browser.post(menu, WM_CHAR, ord("m"), 1)
        self.wait("mute menu to close", lambda: menu not in self.windows())

    def active_fixture(self, server, page):
        url = server.url(page)
        count = server.beacons(page)
        self.browser.navigate(self.frame, url)
        self.wait(
            f"fixture {page} to render",
            lambda: server.beacons(page) > count
            and self.browser.state(self.frame)
            == (f"Astra Fixture {page.title()} — Astra", url),
        )

    def observe_mute(self, phase, expected):
        address = self.browser.state(self.frame)[1]
        self.press(ord("U"), VK_CONTROL, VK_SHIFT)
        dialog = self.dialog("Playback statistics")
        text = self.wait("statistics text edit", lambda: self.child(dialog, "Edit"))
        value = ctypes.create_unicode_buffer(2048)
        self.browser.send(text, WM_GETTEXT, len(value), value)
        summary = value.value.partition("\n")[0].strip()
        fields = summary.split(" · ")
        observed = "Tab muted" in fields
        self.report[phase] = {
            "url": address,
            "playback_statistics": summary,
            "muted": observed,
        }
        self.close_dialog(dialog)
        if fields[0] != "No top-level media" or observed != expected:
            raise SmokeFailure(
                f"{phase}: expected silent fixture with muted={expected}, read {summary!r}"
            )

    def committed_mute(self, profile, expected):
        db = profile / "profiles" / "Default" / "session.sqlite3"
        if not db.is_file():
            return None
        with closing(
            sqlite3.connect(db.as_uri() + "?mode=ro", uri=True, timeout=0.05)
        ) as conn:
            rows = conn.execute(
                "SELECT kind, payload FROM session_rows WHERE kind IN (0, 4)"
            ).fetchall()
        snapshot = {"tabs": {}, "origins": []}
        for kind, payload in rows:
            record = json.loads(payload)
            if kind == 0:
                snapshot["origins"] = record["muted_sites"]
            else:
                snapshot["tabs"][record["url"]] = record["muted"]
        self.report["committed_mute"] = snapshot
        return snapshot == expected

    def dismiss_dialogs(self):
        if self.frame and self.browser.owns(self.frame):
            self.browser.post(self.frame, WM_CANCELMODE)
        super().dismiss_dialogs()

    def run(self, other):
        self.deadline = time.monotonic() + self.args.timeout
        with self.session("isolated") as (_, profile):
            self.observe_mute("initial_tab", False)
            self.mute(self.tab_anchor())
            self.observe_mute("tab_mute", True)
            self.press(ord("T"), VK_CONTROL)
            self.wait(
                "new tab before navigation",
                lambda: self.browser.state(self.frame) == ("New tab — Astra", ""),
            )
            self.active_fixture(self.fixture, "two")
            self.observe_mute("same_origin_without_tab_mute", False)
            self.mute(submenu="p")
            self.observe_mute("site_mute", True)
            self.active_fixture(self.fixture, "three")
            self.observe_mute("same_origin_after_navigation", True)
            self.active_fixture(other, "four")
            self.observe_mute("different_origin", False)

            first = self.fixture.url("one")
            origin = urlsplit(first).netloc
            expected = {
                "origins": [f"http://{origin}"],
                "tabs": {first: True, other.url("four"): False},
            }
            self.wait(
                "committed mute settings",
                lambda: self.committed_mute(profile, expected),
            )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--timeout", type=float, default=6)
    args = parser.parse_args()
    if not 0 < args.timeout < float("inf"):
        parser.error("--timeout must be positive and finite")
    args.exe = args.exe.resolve(strict=True)
    args.out.mkdir(parents=True, exist_ok=True)
    with args.exe.open("rb") as executable:
        report = {
            "executable": str(args.exe),
            "sha256": hashlib.file_digest(executable, "sha256").hexdigest(),
            "status": "failed",
            "checks": {},
        }
    try:
        with (
            tempfile.TemporaryDirectory(
                prefix="astra-mute-", ignore_cleanup_errors=True
            ) as root,
            loopback_fixture() as site,
            loopback_fixture() as other,
        ):
            test = MuteRun(args, site, Path(root))
            report["checks"] = test.report
            test.run(other)
        report["status"] = "passed"
    except (OSError, SmokeFailure, sqlite3.Error, subprocess.SubprocessError) as error:
        report["failure"] = str(error)
        print(f"FAIL  {error}", flush=True)
    finally:
        (args.out / "results.json").write_text(
            json.dumps(report, indent=2) + "\n", encoding="utf-8"
        )
    return int(report["status"] != "passed")


if __name__ == "__main__":
    raise SystemExit(main())
