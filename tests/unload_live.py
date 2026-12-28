"""Exercise manual tab unload and reload on an isolated Astra desktop."""

import argparse
import ctypes
from ctypes import wintypes
from dataclasses import asdict
import hashlib
import json
import os
from pathlib import Path
import sys
import tempfile
import time

from closing import IDCANCEL, IDOK
from isolated_checks import check_desktop
from msaa_live import ROLE_PAGE_TAB, client_for, require
from smoke import WM_CLOSE, SmokeFailure
from tabs_live import STATE_BUSY, WM_COMMAND, TabsLive, local_tabs
from wheel_live import IsolatedWheel


BLANK = "New tab \u2014 Astra", ""
PROMPT = "Unload tab"


def job_processes(browser_pid):
    # Query the dedicated runner job of this process. Exclude the Python
    # fixture and retain image basenames only.
    sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "benchmarks"))
    try:
        from runner import Windows
        from counters import WindowsMetrics
    finally:
        sys.path.pop(0)
    try:
        api = Windows()
        for capacity in (64, 256, 1024):
            pid_size = ctypes.sizeof(ctypes.c_size_t)
            buffer = ctypes.create_string_buffer(8 + capacity * pid_size)
            if api.query_job(None, 3, buffer, len(buffer), None):  # JobObjectBasicProcessIdList
                count = ctypes.cast(buffer, ctypes.POINTER(wintypes.DWORD))[1]
                ids = ctypes.cast(ctypes.byref(buffer, 8), ctypes.POINTER(ctypes.c_size_t))
                pids = set(ids[:count])
                if browser_pid not in pids or os.getpid() not in pids:
                    return {"unavailable": "The fixture and Astra were not in the same job snapshot"}
                pids.remove(os.getpid())
                names = api.image_names(pids)
                with WindowsMetrics() as metrics:
                    sample = metrics.sample(pids)
                return {
                    "count": len(pids), "images": names, "unidentified": len(pids) - sum(names.values()),
                    "private_ws_bytes": sample.get("private_ws_bytes"),
                    "private_commit_bytes": sample.get("private_commit_bytes"),
                }
            error = ctypes.get_last_error()
            if error != 234:  # ERROR_MORE_DATA
                return {"unavailable": f"QueryInformationJobObject error {error}"}
        return {"unavailable": "The job snapshot exceeded the observation limit"}
    except OSError as error:
        return {"unavailable": f"Process inspection error {error.winerror}"}


class UnloadLive(TabsLive):
    def __init__(self, args, profiles, server, isolated):
        super().__init__(args, profiles, server)
        self.isolated = isolated
        self.native = isolated.native()
        self.process_observations = {}

    def first_frame(self):
        frame = super().first_frame()
        if frame:
            self.isolated.window_thread(self.browser, frame)
        return frame

    def unload(self, page, *, confirmed):
        self.menu("y", "u", tab=page)  # Tab memor&y → &Unload tab…
        dialog = self.dialog(PROMPT)
        self.isolated.window_thread(self.browser, dialog)
        require(self.dialog_text(dialog), "Unload confirmation has no message")
        label, command = ("Yes", IDOK) if confirmed else ("No", IDCANCEL)
        button = self.native.find_child(dialog, None, "Button", label)
        require(button, f"Unload confirmation has no {label} button")
        self.browser.require_owned(button)
        self.browser.post(dialog, WM_COMMAND, command, button)
        self.wait("the unload confirmation to dismiss", lambda: not self.browser.owns(dialog))

    def requests(self, page):
        with self.server.lock:
            return self.server.documents[page]

    def hold_without_reload(self, page, expected, selected, seconds=0.45):
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            self.browser.ensure_running()
            require(self.requests(page) == expected, "The tab reloaded before it was selected")
            require(self.browser.state(self.frame) == selected, "The selected tab changed")
            time.sleep(0.05)

    def retained_tabs(self, expected, *, new_blank=False):
        urls = set(expected) | ({""} if new_blank else set())

        def retained():
            rows = self.committed_tabs()
            ids = {row["url"]: row["id"] for row in rows}
            if len(rows) != len(urls) or set(ids) != urls:
                return None
            return ids if all(ids[url] == tab for url, tab in expected.items()) else None

        return self.wait("the existing tab IDs and URLs to be preserved", retained)

    def unloaded_status(self, title):
        def unloaded():
            status = self.tab_description(title)
            return status if status.startswith("Unloaded") else None

        return self.wait("the tab's native Unloaded status", unloaded)

    def reselect(self, page, title, before):
        require(self.requests(page) == before, "Unexpected request before tab selection")
        with client_for(self, self.frame) as client:
            client.invoke(client.find(client.children(), title, ROLE_PAGE_TAB))
        self.wait(
            "the selected tab to report a fresh document",
            lambda: (self.requests(page) if page == 1 else self.server.observed(page).document)
            > before,
        )
        after = self.active(page)
        self.hold_without_reload(page, before + 1, self.browser.state(self.frame))
        require(self.requests(page) == before + 1, "Selecting the tab caused extra page loads")
        if page != 1:
            require(after.document == before + 1, "Missing the reloaded document report")
        require(
            not self.tab_description(self.tab_name(page)).startswith("Unloaded"),
            "The loaded tab still reports Unloaded",
        )
        return after

    def run(self):
        with self.session("manual-unload", (1, 3)):
            tabs = {tab["url"]: tab["id"] for tab in self.committed_tabs()}
            original = self.active(3)
            active_title, active_url = self.tab_name(3), self.server.url(3)
            selected = f"{active_title} \u2014 Astra", active_url
            self.wait(
                "the active fixture to finish loading",
                lambda: not self.layout()[active_title][1] & STATE_BUSY,
            )
            require(self.requests(3) == original.document == 1, "Unexpected initial page load")
            self.unload(3, confirmed=False)
            self.hold_without_reload(3, 1, selected)
            require(self.server.observed(3) == original, "The cancel action changed the document")
            require(
                not self.tab_description(active_title).startswith("Unloaded"),
                "The cancel action unloaded the tab",
            )
            self.retained_tabs(tabs)
            self.passed("Cancel unload", {"document": asdict(original), "requests": 1})

            pid = self.browser.process.pid
            self.process_observations["before"] = job_processes(pid)
            self.unload(3, confirmed=True)
            self.wait("a new blank active tab", lambda: self.browser.state(self.frame) == BLANK)
            active_status = self.unloaded_status(active_title)
            tabs = self.retained_tabs(tabs, new_blank=True)

            background = self.requests(1)
            background_title, background_url = self.tab_name(1), self.server.url(1)
            require(background == 1, "Unexpected background page load")
            # Only the script-free fixture is eligible for real suspension.
            self.menu("y", "s", tab=1)

            def suspended():
                if refusal := self.window("#32770", title="Suspend tab"):
                    raise SmokeFailure(self.dialog_text(refusal) or "Suspension refused")
                return self.tab_description(background_title).startswith("Sleeping")

            self.wait("the background tab to enter sleep before unloading", suspended)
            self.process_observations["last_tab_suspended"] = job_processes(pid)
            self.hold_without_reload(1, 1, BLANK)
            self.unload(1, confirmed=True)
            background_status = self.unloaded_status(background_title)
            self.hold_without_reload(1, 1, BLANK, seconds=2)
            require(self.requests(3) == 1, "The active fixture reloaded while both tabs were unloaded")
            require(
                self.tab_description(active_title) == active_status,
                "The first tab stopped reporting Unloaded before selection",
            )
            self.process_observations["both_tabs_unloaded"] = job_processes(pid)
            self.retained_tabs(tabs)

            reloaded = self.reselect(3, active_title, original.document)
            self.retained_tabs(tabs)
            self.passed(
                "Unload active tab",
                {
                    "url": active_url, "tab_id": tabs[active_url], "native_status": active_status,
                    "blank_opened": True, "before": asdict(original), "after": asdict(reloaded),
                    "requests": self.requests(3),
                },
            )

            self.reselect(1, background_title, background)
            self.retained_tabs(tabs)
            self.passed(
                "Unload suspended background tab",
                {
                    "url": background_url, "tab_id": tabs[background_url],
                    "native_status": background_status, "selection_preserved": True,
                    "requests_before": background, "requests": self.requests(1),
                },
            )

            self.browser.post(self.frame, WM_CLOSE)
            require(
                self.browser.process.wait(timeout=self.args.timeout) == 0,
                "Astra failed to close cleanly",
            )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    isolated = IsolatedWheel()
    check_desktop()
    args.exe = args.exe.resolve(strict=True)
    args.out.mkdir(parents=True, exist_ok=True)
    args.timeout = 5
    started = time.monotonic()
    with args.exe.open("rb") as executable:
        checksum = hashlib.file_digest(executable, "sha256").hexdigest()
    report = {
        "status": "failed", "exe": str(args.exe), "sha256": checksum,
        "scope": "manual unload of loopback tabs on a non-input desktop",
    }
    try:
        with (
            tempfile.TemporaryDirectory(prefix="astra-unload-", ignore_cleanup_errors=True) as root,
            local_tabs() as server,
        ):
            server.release.set()  # Page 3 needs no artificial busy-state delay here.
            suite = UnloadLive(args, Path(root).resolve(), server, isolated)
            report["checks"] = suite.checks
            report["owned_job_processes"] = suite.process_observations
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
