"""Suspend and reload a background tab from Astra's native Task Manager."""

import argparse
import base64
import hashlib
import json
from pathlib import Path
from queue import Empty, Queue
import subprocess
import tempfile
from threading import Thread
import time

import lifecycle
import smoke


SUSPEND = 102
RELOAD = 104
WM_COMMAND = 0x0111
PAGES = ("idle", "front")  # Both lifecycle fixtures are plain HTML.

# Keep the existing MSAA reader alive across samples so Windows PowerShell
# starts and compiles the interop assembly only once.
ACCESS = (
    "$ProgressPreference = 'SilentlyContinue'\n"
    + lifecycle.ACCESS.split("@{tabs=", 1)[0]
    .replace("DIALOG_HANDLE", "$dialog")
    .replace("ASTRA_PID", "$browserPid")
    .replace(
        "    $count =",
        "    if ($selection) { [void]$o.accSelect(2, [int]$selection) }\n    $count =",
    )
    + r"""
while ($null -ne ($line = [Console]::ReadLine())) {
    $dialog, $browserPid, $selection = $line.Split(' ') | ForEach-Object { [long]$_ }
    try {
        @{tabs=@(Read-AstraRows 108)} | ConvertTo-Json -Depth 4 -Compress
    } catch {
        @{error=$_.Exception.Message} | ConvertTo-Json -Compress
    }
}
"""
)


class TaskRows:
    def __enter__(self):
        self.results = Queue()
        command = base64.b64encode(ACCESS.encode("utf-16-le")).decode("ascii")
        self.process = subprocess.Popen(
            [
                "powershell.exe",
                "-NoProfile",
                "-NonInteractive",
                "-EncodedCommand",
                command,
            ],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            encoding="utf-8",
            creationflags=subprocess.CREATE_NO_WINDOW,
        )
        self.reader = Thread(target=self.collect, daemon=True)
        self.reader.start()
        return self

    def collect(self):
        for line in self.process.stdout:
            self.results.put(line)
        self.results.put(None)

    def __exit__(self, *exc):
        self.process.stdin.close()
        try:
            self.process.wait(timeout=1)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait()
        self.reader.join()
        self.process.stdout.close()

    def read(self, hwnd, pid, selection=0):
        self.process.stdin.write(f"{hwnd} {pid} {selection}\n")
        self.process.stdin.flush()
        try:
            line = self.results.get(timeout=5)
        except Empty:
            raise smoke.SmokeFailure(
                "Task Manager accessibility read timed out"
            ) from None
        if line is None:
            raise smoke.SmokeFailure("Task Manager accessibility reader exited")
        sample = json.loads(line)
        lifecycle.require(
            "tabs" in sample, f"Task Manager accessibility read failed: {sample}"
        )
        return sample["tabs"]


class QuickSleep(lifecycle.Lifecycle):
    def open_manager(self):
        self.browser.stroke(self.frame, smoke.VK_SHIFT, False)
        self.browser.key(self.frame, 27, smoke.VK_SHIFT)
        return self.wait("Browser Task Manager", self.manager)

    def close_manager(self, hwnd, command=None):
        if command is None:
            self.browser.post(hwnd, smoke.WM_CLOSE)
        else:
            self.browser.post(hwnd, WM_COMMAND, command)
        self.wait("Task Manager to close", lambda: not self.manager())

    def inspect(self, reader, expected, command=None):
        deadline = time.monotonic() + self.args.timeout
        pid = self.browser.process.pid
        while True:
            hwnd = self.open_manager()
            rows = reader.read(hwnd, pid)
            lifecycle.require(
                {row["name"] for row in rows} == {"Lifecycle idle", "Lifecycle front"}
                and len(rows) == len(PAGES),
                f"Unexpected Task Manager rows: {rows!r}",
            )
            states = {
                row["name"].removeprefix("Lifecycle "): row["details"]
                .split(",", 1)[0]
                .removeprefix("Activity: ")
                for row in rows
            }
            if states == {"idle": expected, "front": "Foreground"}:
                if command is not None:
                    lifecycle.require(
                        self.signals().get("idle") == 1,
                        "The idle fixture reloaded before the Task Manager reload",
                    )
                    idle = next(
                        i
                        for i, row in enumerate(rows, 1)
                        if row["name"] == "Lifecycle idle"
                    )
                    reader.read(hwnd, pid, selection=idle)
                self.close_manager(hwnd, command)
                return states
            self.close_manager(hwnd)
            if time.monotonic() >= deadline:
                raise smoke.SmokeFailure(
                    f"Expected idle to be {expected} and front Foreground, got {states}"
                )

    def run(self, reader, report):
        self.report = report
        self.launch()
        for index, name in enumerate(PAGES):
            if index:
                self.browser.key(self.frame, ord("T"), smoke.VK_CONTROL)
                self.blank_tab(self.frame)
            self.browser.navigate(
                self.frame, f"http://127.0.0.1:{self.server.server_port}/{name}"
            )
            self.wait(f"the {name} fixture", lambda: self.at(name))
        report["before_suspend"] = self.inspect(reader, "Background", SUSPEND)
        report["after_suspend"] = self.inspect(reader, "Suspended", RELOAD)
        self.wait(
            "the background reload request", lambda: self.signals().get("idle") == 2
        )
        report["after_reload"] = self.inspect(reader, "Background")
        report["requests"] = self.signals()
        lifecycle.require(
            report["requests"].get("front") == 1, "Foreground fixture was reloaded"
        )
        self.passed(
            "Task Manager suspended the idle tab and reloaded it in the background"
        )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--out", type=Path, default=Path("out/quick-sleep"))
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
                prefix="astra-quick-sleep-", ignore_cleanup_errors=True
            ) as root,
            lifecycle.fixtures() as server,
            TaskRows() as reader,
        ):
            test = QuickSleep(args, Path(root) / "profile", server)
            report["checks"] = test.checks
            try:
                test.run(reader, report)
                test.close_fixtures()
                report["status"] = "passed"
            finally:
                if test.browser:
                    if hwnd := test.manager():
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
