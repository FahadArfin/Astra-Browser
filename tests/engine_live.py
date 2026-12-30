"""Observe the shared WebView2 runtime, idle state and manual reclamation."""

import argparse
from contextlib import closing
import ctypes
import hashlib
import json
from pathlib import Path
import re
import sqlite3
import subprocess
import tempfile
import time

from features import LB_GETTEXT, LB_SETCURSEL
from isolated_checks import check_desktop
import lifecycle
import quick_sleep
from site_isolation import INSPECT_PROCESS
import smoke
from tab_memory import cells
from task_actions import IDOK, KEEP_AWAKE, WAKE, TaskActions


PAGES = {"idle": "127.0.0.1", "peer": "localhost", "front": "127.0.0.1"}
SETTINGS = {
    "mode": "Performance",
    "sleep_minutes": 1,
    "memory_mb": 0,
    "release_sleepers": False,
    "lean_streaming": False,
    "tab_previews": False,
}
IDLE_AFTER = 22.5  # Half of the Performance mode hint at 45 seconds.
INVESTIGATE = 114
LB_GETCOUNT = 0x018B
VK_F8 = 0x77
RANK = re.compile(r"Private commit · ([0-9]+\.[0-9]+) MiB · (.+) \(PID ([0-9]+)\)")
SAMPLE = lifecycle.ACCESS.rsplit("@{tabs=", 1)[0] + r"""
$clock = [Diagnostics.Stopwatch]::StartNew()
do {
    $sample = @{tabs=@(Read-AstraRows 108); processes=@(Read-AstraRows 107)}
    $mapped = @($sample.tabs | Where-Object {
        $_.details -match 'Renderer PID\(s\): [0-9]+'
    }).Count
    if ($mapped -eq TAB_COUNT -or $clock.Elapsed.TotalSeconds -ge 4) { break }
    Start-Sleep -Milliseconds 150
} while ($true)
$sample | ConvertTo-Json -Depth 4 -Compress
"""


def title(name):
    return f"Lifecycle {name}"


def statuses(idle, peer, front, *, keep_awake=True):
    return {
        title("idle"): (idle, "Automatic"),
        title("peer"): (peer, "Keep awake" if keep_awake else "Automatic"),
        title("front"): (front, "Automatic"),
    }


class EngineLive(TaskActions):
    def configure(self):
        self.launch()
        self.close_fixtures()
        database = self.profile / "profiles" / "Default" / "session.sqlite3"
        where = " WHERE kind=0 AND owner=0 AND position=0"
        with closing(sqlite3.connect(database)) as db, db:
            settings = json.loads(
                db.execute("SELECT payload FROM session_rows" + where).fetchone()[0]
            )
            settings.update(SETTINGS)
            db.execute(
                "UPDATE session_rows SET payload=?" + where, (json.dumps(settings),)
            )
        self.report["settings"] = SETTINGS

    def shared_runtime(self, manager, urls):
        script = (
            SAMPLE.replace("DIALOG_HANDLE", str(manager))
            .replace("ASTRA_PID", str(self.browser.process.pid))
            .replace("TAB_COUNT", str(len(urls)))
        )
        result = subprocess.run(
            ["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", script],
            check=True,
            stdout=subprocess.PIPE,
            timeout=10,
            creationflags=subprocess.CREATE_NO_WINDOW,
        )
        sample = json.loads(result.stdout.decode("utf-8-sig"))
        self.report["engine_sample"] = sample
        processes = {int(cells(row)["PID"]): row["name"] for row in sample["processes"]}
        browser_pids = [pid for pid, role in processes.items() if role == "Browser"]
        lifecycle.require(
            len(browser_pids) == 1 and processes.get(self.browser.process.pid) == "Browser UI",
            f"Expected one WebView2 browser in the Astra profile, got {processes!r}",
        )
        tabs = {row["name"]: cells(row) for row in sample["tabs"]}
        lifecycle.require(
            len(sample["tabs"]) == len(urls) and tabs.keys() == urls.keys(),
            f"Unexpected engine sample tabs: {sample['tabs']!r}",
        )
        mappings = {}
        for name, tab in tabs.items():
            mapping = tab.get("Renderer PID(s)", "")
            lifecycle.require(
                tab.get("Address") == urls[name]
                and re.fullmatch(r"\d+(?: \+ \d+)*", mapping),
                f"Missing renderer mapping for {name}: {tab!r}",
            )
            pids = [int(pid) for pid in mapping.split(" + ")]
            lifecycle.require(
                all(processes.get(pid) == "Renderer" for pid in pids),
                f"{name} references renderers outside the engine process sample: {pids!r}",
            )
            mappings[name] = pids
        self.report["runtime"] = {"browser_pid": browser_pids[0], "tab_renderers": mappings}
        self.passed("All three tabs mapped to renderers in one WebView2 runtime process list")

    def open_investigation(self, manager):
        self.browser.post(manager, quick_sleep.WM_COMMAND, INVESTIGATE)
        chooser = self.wait(
            "the resource investigation picker", lambda: self.dialog("Investigate resources")
        )
        control = self.native.find_child(chooser, None, "ListBox", None)
        lifecycle.require(control, "Resource investigation picker is missing its list")
        count = self.browser.send(control, LB_GETCOUNT, 0, ctypes.c_int())
        lifecycle.require(0 < count <= 25, f"Unexpected investigation choice count: {count}")
        labels = []
        for index in range(count):
            label = ctypes.create_unicode_buffer(256)
            size = self.browser.send(control, LB_GETTEXT, index, label)
            lifecycle.require(
                0 < size < len(label), "Could not read a resource investigation choice"
            )
            labels.append(label.value)
        return chooser, control, labels

    def choose_investigation(self, chooser, control, index):
        selected = self.browser.send(control, LB_SETCURSEL, index, ctypes.c_int())
        lifecycle.require(selected == index, f"Investigation choice {index} could not be selected")
        self.browser.post(chooser, quick_sleep.WM_COMMAND, IDOK)
        self.wait("the picker to close", lambda: not self.browser.owns(chooser))

    def investigation(self, manager):
        chooser, control, labels = self.open_investigation(manager)
        self.report["investigation_choices"] = labels
        coverage_label = "Sample coverage and attribution"
        lifecycle.require(
            labels.count(coverage_label) == 1, "Missing resource sample coverage choice"
        )
        lifecycle.require(
            labels.count("Background tabs by renderer usage") == 1,
            "Missing background tab ranking choice",
        )
        self.choose_investigation(chooser, control, labels.index(coverage_label))
        caption = "Resource sample coverage"
        coverage = self.wait(caption, lambda: self.dialog(caption))
        edit = self.browser.address(coverage)
        lifecycle.require(edit, "Resource coverage is missing its report text")
        body = ctypes.create_unicode_buffer(8192)
        self.browser.send(edit, smoke.WM_GETTEXT, len(body), body)
        self.report["resource_coverage"] = body.value
        lifecycle.require(
            re.search(r"[1-9]\d* listed processes · 3 listed tabs", body.value)
            and re.search(r"Private commit · [1-9]\d* processes measured", body.value)
            and "Background tabs · 2 hidden when Task Manager opened" in body.value
            and "Shared renderer RAM is reported on its process row" in body.value,
            f"Incomplete resource coverage report: {body.value!r}",
        )
        self.browser.post(coverage, smoke.WM_CLOSE)
        self.wait(
            "the resource coverage report to close", lambda: not self.browser.owns(coverage)
        )

        chooser, control, labels = self.open_investigation(manager)
        ranked = [
            (index, match)
            for index, label in enumerate(labels)
            if (match := RANK.fullmatch(label))
        ]
        values = [float(match[1]) for _, match in ranked]
        lifecycle.require(
            1 <= len(values) <= 3 and values == sorted(values, reverse=True),
            f"Unexpected private commit ranking: {labels!r}",
        )
        index, leader = ranked[0]
        self.choose_investigation(chooser, control, index)
        self.browser.post(manager, quick_sleep.WM_COMMAND, INSPECT_PROCESS)
        detail = self.wait("the ranked process details", lambda: self.dialog("Process details"))
        heading = f"{leader[2]} · PID {leader[3]}\r\n"
        control = None
        while control := self.native.find_child(detail, control, "Edit", None):
            text = ctypes.create_unicode_buffer(8192)
            self.browser.send(control, smoke.WM_GETTEXT, len(text), text)
            if text.value.startswith(heading):
                self.report["ranked_process"] = {"choice": labels[index], "details": text.value}
                break
        else:
            raise smoke.SmokeFailure(f"The ranked process picker did not select {heading.strip()}")
        self.browser.post(detail, smoke.WM_CLOSE)
        self.wait(
            "the ranked process details to close", lambda: not self.browser.owns(detail)
        )
        self.passed("Resource investigation reported sample coverage and selected the ranked process")

    def run(self, reader, report):
        self.report = report
        self.configure()
        self.launch()
        urls = {}
        for index, (name, host) in enumerate(PAGES.items()):
            if index:
                if index == 1:
                    hidden_start = time.monotonic()
                self.browser.key(self.frame, ord("T"), smoke.VK_CONTROL)
                self.blank_tab(self.frame)
            url = f"http://{host}:{self.server.server_port}/{name}"
            urls[title(name)] = url
            self.browser.navigate(self.frame, url)
            self.wait(
                f"the {name} fixture",
                lambda: self.browser.state(self.frame) == (f"{title(name)} — Astra", url),
            )

        manager, rows = self.observe(
            reader,
            "initial_activity",
            statuses("Background", "Background", "Foreground", keep_awake=False),
        )
        self.shared_runtime(manager, urls)
        self.investigation(manager)
        self.select(reader, manager, rows, title("peer"))
        self.close_manager(manager, KEEP_AWAKE)

        delay = IDLE_AFTER + 0.75 - (time.monotonic() - hidden_start)
        if delay > 0:
            time.sleep(delay)
        manager, _ = self.observe(
            reader, "idle_activity", statuses("Idle", "Active background", "Foreground")
        )
        report["idle_activity"]["elapsed_seconds_since_tab_switch"] = round(
            time.monotonic() - hidden_start, 2
        )
        self.close_manager(manager)
        self.passed("Performance mode exposed the quiet hidden tab as Idle while its peers remained active")

        initial_requests = dict.fromkeys(PAGES, 1)
        lifecycle.require(
            self.signals() == initial_requests, f"Unexpected fixture requests: {self.signals()!r}"
        )
        self.browser.stroke(self.frame, smoke.VK_SHIFT, False)
        self.browser.key(self.frame, VK_F8, smoke.VK_CONTROL, smoke.VK_SHIFT)
        manager, rows = self.observe(
            reader, "after_reclaim", statuses("Unloaded", "Active background", "Foreground")
        )
        report["requests_after_reclaim"] = self.signals()
        lifecycle.require(
            report["requests_after_reclaim"] == initial_requests,
            "A fixture reloaded during reclamation",
        )
        self.select(reader, manager, rows, title("idle"))
        self.close_manager(manager, WAKE)
        self.wait(
            "the restored page to load", lambda: self.at("idle") and self.signals().get("idle") == 2
        )
        report["requests_after_wake"] = self.signals()
        lifecycle.require(
            report["requests_after_wake"] == {**initial_requests, "idle": 2},
            f"Wake reloaded an unexpected page: {report['requests_after_wake']!r}",
        )
        self.passed("Manual reclamation unloaded the idle tab and Wake restored only that page")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    check_desktop()
    args.timeout = 6
    args.exe = args.exe.resolve(strict=True)
    args.out.mkdir(parents=True, exist_ok=True)
    with args.exe.open("rb") as stream:
        report = {
            "exe": str(args.exe),
            "sha256": hashlib.file_digest(stream, "sha256").hexdigest(),
            "status": "failed",
        }
    lifecycle.PAGES["peer"] = "<h1>Keep-awake fixture</h1>"
    try:
        with (
            tempfile.TemporaryDirectory(prefix="astra-engine-", ignore_cleanup_errors=True) as root,
            lifecycle.fixtures() as server,
            quick_sleep.TaskRows() as reader,
        ):
            test = EngineLive(args, Path(root) / "profile", server)
            report["checks"] = test.checks
            try:
                test.run(reader, report)
                test.close_fixtures()
                report["status"] = "passed"
            finally:
                if test.browser:
                    test.browser.cleanup()
    except Exception as error:
        report["error"] = str(error)
        raise
    finally:
        lifecycle.PAGES.pop("peer", None)
        (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
