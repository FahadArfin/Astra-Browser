"""Verify automatic tab unloading and site exclusions in a disposable profile."""

import argparse
from contextlib import closing
import ctypes
from ctypes import wintypes
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import sys
import tempfile
import time
from unittest.mock import patch

from isolated_checks import check_desktop
from msaa_live import ROLE_PAGE_TAB, client_for, require
from smoke import Browser, VK_CONTROL, WM_CLOSE, bind, win_error
from tabflows import fixture_title
from tabs_live import STATE_BUSY, SlowAsset, local_tabs
from unload_live import BLANK, UnloadLive
from wheel_live import IsolatedWheel


PROFILE_SETTINGS = {
    "memory_mb": 1,
    "sleep_minutes": 1,
    "release_sleepers": False,
    "tab_previews": False,
    "exclusions": ["localhost"],
}
HIDDEN_SECONDS = 60
UNLOAD_DEADLINE = 78
CRITICAL_COMMIT_BYTES = 2 * 1024 * 1024


def seed_profile(root):
    # Load the settings through the same v1 snapshot path as navigation_buttons.py.
    directory = root / "profiles" / "Default"
    (directory / "WebView2").mkdir(parents=True)
    (root / ".astra-data-v1").touch()
    (directory / ".astra-profile-v1").touch()
    with closing(sqlite3.connect(directory / "session-backups.sqlite3")) as db, db:
        db.execute("PRAGMA user_version = 1")
        db.execute("CREATE TABLE snapshots (id INTEGER PRIMARY KEY, payload TEXT NOT NULL)")
        db.execute(
            "INSERT INTO snapshots VALUES (1, ?)",
            (json.dumps({"settings": PROFILE_SETTINGS}),),
        )


class MemoryStatus(ctypes.Structure):
    _fields_ = [
        ("length", wintypes.DWORD),
        ("load", wintypes.DWORD),
        ("total_phys", ctypes.c_uint64),
        ("available_phys", ctypes.c_uint64),
        ("total_page_file", ctypes.c_uint64),
        ("available_page_file", ctypes.c_uint64),
        ("total_virtual", ctypes.c_uint64),
        ("available_virtual", ctypes.c_uint64),
        ("available_extended_virtual", ctypes.c_uint64),
    ]


def browser_private_commit(pid):
    sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "benchmarks"))
    try:
        from counters import WindowsMetrics
    finally:
        sys.path.pop(0)
    with WindowsMetrics() as metrics:
        return metrics.sample({pid})["private_commit_bytes"]


class PressureFixture(SlowAsset):
    def do_GET(self):
        if self.path != "/tabflows/page/03":
            return super().do_GET()
        # The excluded page must independently qualify as a script-free
        # article. LocalTabs already gives this page the localhost origin.
        with self.server.lock:
            self.server.documents[3] += 1
            revision = self.server.documents[3]
        title = fixture_title(3, revision)
        self.respond(
            "text/html; charset=utf-8",
            f'<!doctype html><link rel="icon" href="data:,"><title>{title}</title><h1>{title}</h1>',
            "no-store",
        )


class PressureLive(UnloadLive):
    def __init__(self, args, profile, server, isolated, report):
        super().__init__(args, profile, server, isolated)
        self.profile = profile
        self.report = report
        self.read_memory = bind(
            ctypes.WinDLL("kernel32", use_last_error=True),
            "GlobalMemoryStatusEx", wintypes.BOOL, ctypes.POINTER(MemoryStatus),
        )

    def require_normal_host(self):
        status = MemoryStatus(length=ctypes.sizeof(MemoryStatus))
        if not self.read_memory(ctypes.byref(status)):
            raise win_error("GlobalMemoryStatusEx")
        self.report["peak_host_memory_load_percent"] = max(
            status.load, self.report.get("peak_host_memory_load_percent", 0)
        )
        require(status.load < 85, f"Host RAM use reached {status.load}%. Browser-only pressure could not be isolated.")

    def wait_for_excluded(self, title):
        def selected():
            expected = f"{title} \u2014 Astra", self.server.url(3)
            role, state = self.layout().get(title, (0, 0))
            return (self.browser.state(self.frame) == expected
                    and role == ROLE_PAGE_TAB and not state & STATE_BUSY)

        self.wait("the excluded static fixture in a finished native tab", selected)

    def wait_for_discard(self, title, excluded_title, selected, hide_requested):
        deadline = hide_requested + UNLOAD_DEADLINE
        description = ""
        while time.monotonic() < deadline:
            self.browser.ensure_running()
            self.require_normal_host()
            require(all(self.requests(page) == 1 for page in (1, 2, 3)),
                    "A fixture reloaded during the pressure sweep")
            require(not self.tab_description(excluded_title).startswith(("Unloaded", "Sleeping")),
                    "The excluded fixture was suspended or unloaded")
            require(self.browser.state(self.frame) == selected, "Astra changed the selected fixture during unloading")
            description = self.tab_description(title)
            age = time.monotonic() - hide_requested
            if description.startswith("Unloaded"):
                require(age >= HIDDEN_SECONDS, f"Automatic unload occurred before the hidden timer ({age:.2f}s)")
                return description, age
            require(not description.startswith("Sleeping"), "The fixture suspended without unloading")
            time.sleep(0.25)
        raise RuntimeError(f"No automatic unload after {UNLOAD_DEADLINE}s. Last description was {description!r}.")

    def run(self):
        self.require_normal_host()
        seed_profile(self.profile)
        env = {key: value for key, value in os.environ.items() if not key.upper().startswith("WEBVIEW2_")}
        env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = (
            f"--disable-background-networking --proxy-server=http://127.0.0.1:{self.server.server_port}"
        )
        with patch.dict(os.environ, env, clear=True):
            self.browser = Browser(self.native, self.args.exe, self.profile, self.args.out, restore=False)
        try:
            self.frame = self.wait("one Astra frame on the isolated desktop", self.first_frame)
            self.wait("the initial blank tab", lambda: self.browser.state(self.frame) == BLANK)
            self.browser.navigate(self.frame, self.server.url(3))
            excluded_title = fixture_title(3, 1)
            self.wait_for_excluded(excluded_title)
            self.browser.key(self.frame, ord("T"), VK_CONTROL)
            self.wait("a blank tab beside the excluded fixture",
                      lambda: self.browser.state(self.frame) == BLANK)

            self.browser.navigate(self.frame, self.server.url(1))
            self.active(1)  # Script-free eligible page, verified loaded before it is hidden.
            title = self.tab_name(1)
            self.report["initial_description"] = self.tab_description(title)
            require(not self.report["initial_description"].startswith(("Unloaded", "Sleeping")), "The fixture did not begin live")

            hide_requested = time.monotonic()
            self.browser.key(self.frame, ord("T"), VK_CONTROL)
            self.wait("a blank foreground tab", lambda: self.browser.state(self.frame) == BLANK)
            self.browser.navigate(self.frame, self.server.url(2))
            self.active(2)
            selected = self.browser.state(self.frame)
            self.wait_order((3, 1, 2))
            original = {row["url"]: row["id"] for row in self.committed_tabs()}
            self.report["tab_ids"] = original
            [(owner, settings)] = self.rows(0)
            require(owner == 0 and all(settings.get(key) == value for key, value in PROFILE_SETTINGS.items()),
                    "The live disposable profile did not load the intended memory policy")

            # Astra includes its UI process in every pressure sample. Its
            # private commit alone puts a 1 MiB target in the Critical range.
            commit = browser_private_commit(self.browser.process.pid)
            self.report["browser_ui_private_commit_bytes_before"] = commit
            require(commit is not None and commit >= CRITICAL_COMMIT_BYTES,
                    "Could not observe Astra's private commit reaching the Critical threshold")

            description, age = self.wait_for_discard(title, excluded_title, selected, hide_requested)
            self.retained_tabs(original)
            self.passed("Automatic pressure unload", {
                "description": description, "elapsed_since_hide_request_seconds": round(age, 2),
                "requests_before_selection": {
                    "background": self.requests(1),
                    "foreground": self.requests(2),
                    "excluded": self.requests(3),
                },
                "foreground_selection_preserved": True,
            })

            with client_for(self, self.frame) as client:
                client.invoke(client.find(client.children(), title, ROLE_PAGE_TAB))
            self.wait("a new request for the discarded tab", lambda: self.requests(1) > 1)
            self.active(1)
            self.hold_without_reload(1, 2, self.browser.state(self.frame))
            require(self.requests(2) == 1, "The foreground control unexpectedly reloaded")
            require(not self.tab_description(self.tab_name(1)).startswith("Unloaded"), "The restored tab still reports Unloaded")
            self.retained_tabs(original)
            self.passed("Reselect discarded tab", {"document_requests": 2, "tab_id": original[self.server.url(1)]})

            with client_for(self, self.frame) as client:
                client.invoke(client.find(client.children(), excluded_title, ROLE_PAGE_TAB))
            self.wait_for_excluded(excluded_title)
            self.hold_without_reload(3, 1, self.browser.state(self.frame))
            self.retained_tabs(original)
            self.passed("Exclude older hidden site from automatic pressure cleanup", {
                "origin": "localhost",
                "document_requests": self.requests(3),
                "tab_id": original[self.server.url(3)],
            })

            self.browser.post(self.frame, WM_CLOSE)
            require(self.browser.process.wait(timeout=self.args.timeout) == 0, "Astra failed to close cleanly")
        finally:
            self.browser.cleanup()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    check_desktop()
    isolated = IsolatedWheel()
    args.exe = args.exe.resolve(strict=True)
    args.out.mkdir(parents=True, exist_ok=True)
    args.timeout = 5
    started = time.monotonic()
    with args.exe.open("rb") as executable:
        checksum = hashlib.file_digest(executable, "sha256").hexdigest()
    report = {
        "status": "failed", "exe": str(args.exe), "sha256": checksum,
        "scope": "Automatic pressure discard and site exclusion with a disposable commit target",
        "profile_settings": PROFILE_SETTINGS, "critical_commit_bytes": CRITICAL_COMMIT_BYTES,
    }
    try:
        with (
            tempfile.TemporaryDirectory(prefix="astra-pressure-", ignore_cleanup_errors=True) as root,
            local_tabs() as server,
        ):
            server.RequestHandlerClass = PressureFixture
            suite = PressureLive(args, Path(root).resolve(), server, isolated, report)
            report["checks"] = suite.checks
            suite.run()
        report["status"] = "passed"
    except Exception as error:
        report["error"] = str(error)
        raise
    finally:
        report["elapsed_seconds"] = round(time.monotonic() - started, 2)
        (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
