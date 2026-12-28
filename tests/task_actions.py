"""Verify Wake, Keep awake, and Close tab from Astra's native Task Manager."""

import argparse
import hashlib
import json
from pathlib import Path
import tempfile

import lifecycle
import quick_sleep
import smoke


WAKE = 103
KEEP_AWAKE = 105
CLOSE_TAB = 106
IDOK = 1
IDLE = "Lifecycle idle"
FRONT = "Lifecycle front"


class TaskActions(quick_sleep.QuickSleep):
    def observe(self, reader, phase, expected):
        def refresh():
            hwnd = self.open_manager()
            rows = reader.read(hwnd, self.browser.process.pid)
            states = {}
            for row in rows:
                cells = dict(cell.split(": ", 1) for cell in row["details"].split(", "))
                states[row["name"]] = (cells.get("Activity"), cells.get("Sleeping"))
            self.report[phase] = {"tab_count": len(rows), "rows": rows}
            if len(rows) == len(expected) and states == expected:
                return hwnd, rows
            self.close_manager(hwnd)
            return None

        return self.wait(f"Task Manager to show {expected}", refresh)

    def select(self, reader, hwnd, rows, name):
        index = next(index for index, row in enumerate(rows, 1) if row["name"] == name)
        reader.read(hwnd, self.browser.process.pid, selection=index)

    def run(self, reader, report):
        self.report = report
        self.launch()
        for index, name in enumerate(quick_sleep.PAGES):
            if index:
                self.browser.key(self.frame, ord("T"), smoke.VK_CONTROL)
                self.blank_tab(self.frame)
            self.browser.navigate(
                self.frame, f"http://127.0.0.1:{self.server.server_port}/{name}"
            )
            self.wait(f"the {name} fixture", lambda: self.at(name))

        hwnd, rows = self.observe(
            reader,
            "before_suspend",
            {IDLE: ("Background", "Automatic"), FRONT: ("Foreground", "Automatic")},
        )
        self.select(reader, hwnd, rows, IDLE)
        self.close_manager(hwnd, quick_sleep.SUSPEND)
        hwnd, rows = self.observe(
            reader,
            "before_wake",
            {IDLE: ("Suspended", "Automatic"), FRONT: ("Foreground", "Automatic")},
        )
        self.select(reader, hwnd, rows, IDLE)
        self.close_manager(hwnd, WAKE)
        self.wait(
            "the awakened idle fixture to become selected", lambda: self.at("idle")
        )
        report["selected_after_wake"] = self.browser.state(self.frame)
        lifecycle.require(
            self.signals().get("idle") == 1, "Wake reloaded the suspended idle fixture"
        )
        self.passed("Wake selected the suspended fixture without reloading it")

        hwnd, rows = self.observe(
            reader,
            "before_keep_awake",
            {IDLE: ("Foreground", "Automatic"), FRONT: ("Background", "Automatic")},
        )
        self.select(reader, hwnd, rows, FRONT)
        self.close_manager(hwnd, KEEP_AWAKE)
        hwnd, rows = self.observe(
            reader,
            "after_keep_awake",
            {
                IDLE: ("Foreground", "Automatic"),
                FRONT: ("Active background", "Keep awake"),
            },
        )
        self.passed(
            "Keep awake persisted on the background fixture after reopening Task Manager"
        )

        self.select(reader, hwnd, rows, IDLE)
        self.browser.post(hwnd, quick_sleep.WM_COMMAND, CLOSE_TAB)
        confirmation = self.wait(
            "Close tab confirmation", lambda: self.dialog("Close tab")
        )
        self.browser.post(confirmation, quick_sleep.WM_COMMAND, IDOK)
        self.wait("Task Manager to close", lambda: not self.manager())
        self.wait("the remaining fixture to become selected", lambda: self.at("front"))
        report["selected_after_close"] = self.browser.state(self.frame)
        hwnd, _ = self.observe(
            reader, "after_close", {FRONT: ("Foreground", "Keep awake")}
        )
        self.close_manager(hwnd)
        report["requests"] = self.signals()
        self.passed("Close tab removed the selected fixture and left one tab")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--out", type=Path, default=Path("out/task-actions"))
    parser.add_argument("--timeout", type=float, default=5)
    args = parser.parse_args()
    if not 0 < args.timeout < float("inf"):
        parser.error("--timeout must be positive and finite")
    args.exe = args.exe.resolve(strict=True)
    args.out.mkdir(parents=True, exist_ok=True)
    report = {
        "exe": str(args.exe),
        "sha256": hashlib.sha256(args.exe.read_bytes()).hexdigest(),
        "status": "failed",
    }
    try:
        with (
            tempfile.TemporaryDirectory(
                prefix="astra-task-actions-", ignore_cleanup_errors=True
            ) as root,
            lifecycle.fixtures() as server,
            quick_sleep.TaskRows() as reader,
        ):
            test = TaskActions(args, Path(root) / "profile", server)
            report["checks"] = test.checks
            try:
                test.run(reader, report)
                test.close_fixtures()
                report["status"] = "passed"
            finally:
                if test.browser:
                    for caption in ("Close tab", "Browser Task Manager"):
                        if hwnd := test.dialog(caption):
                            test.browser.post(hwnd, smoke.WM_CLOSE)
                    test.browser.cleanup()
    except Exception as error:
        report["error"] = str(error)
        raise
    finally:
        (args.out / "results.json").write_text(
            json.dumps(report, indent=2) + "\n", encoding="utf-8"
        )


if __name__ == "__main__":
    main()
