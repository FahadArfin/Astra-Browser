"""Verify Astra Task Manager renderer memory for two local tabs."""

import argparse
from collections import Counter
import hashlib
import json
from pathlib import Path
import re
import subprocess
import tempfile

import lifecycle
import quick_sleep
import smoke


PAGES = {"idle": "127.0.0.1", "front": "localhost"}
REFRESH_TIMEOUT = 6
ACCESS = (
    lifecycle.ACCESS.rsplit("@{tabs=", 1)[0]
    + r"""
function Read-AstraSample {
    @{tabs=@(Read-AstraRows 108); processes=@(Read-AstraRows 107)}
}
$clock = [Diagnostics.Stopwatch]::StartNew()
$initial = Read-AstraSample
$sample = $initial
do {
    Start-Sleep -Milliseconds 100
    $sample = Read-AstraSample
    $refreshed = [bool]($sample.processes | Where-Object {
        $_.name -in "Renderer", "GPU" -and $_.details -match '\bCPU %: [0-9]'
    })
    # The renderer-to-frame mapping arrives independently of CPU counters.
    # Wait for both data sources before comparing a single refresh.
    $mapped = @($sample.tabs | Where-Object {
        $_.details -match 'Renderer PID\(s\): [0-9]+, Renderer RAM: (Shared|[0-9])'
    }).Count -eq 2
} until (($refreshed -and $mapped) -or $clock.Elapsed.TotalSeconds -ge 4.5)
@{
    initial=$initial
    sample=$sample
    refreshed=$refreshed
    elapsed_seconds=$clock.Elapsed.TotalSeconds
} | ConvertTo-Json -Depth 5 -Compress
"""
)


def cells(row):
    return dict(part.split(": ", 1) for part in row["details"].split(", "))


def attributed_renderers(sample, urls):
    tabs = {row["name"]: cells(row) for row in sample["tabs"]}
    lifecycle.require(
        len(sample["tabs"]) == len(urls) and tabs.keys() == urls.keys(),
        f"Unexpected Task Manager tabs: {sample['tabs']!r}",
    )
    renderer_rows = (
        cells(row) for row in sample["processes"] if row["name"] == "Renderer"
    )
    renderers = {process["PID"]: process for process in renderer_rows}
    counts = Counter(tab.get("Renderer PID(s)") for tab in tabs.values())
    observations = {}
    for title, tab in tabs.items():
        pid = tab.get("Renderer PID(s)")
        ram = tab.get("Renderer RAM")
        lifecycle.require(
            tab.get("Address") == urls[title], f"Wrong address for {title}"
        )
        lifecycle.require(
            pid in renderers, f"{title} has no matching renderer PID: {pid!r}"
        )
        working_set = renderers[pid].get("Working set")
        lifecycle.require(
            working_set and re.fullmatch(r"[0-9]+(?:\.[0-9]+)?", working_set),
            f"Renderer {pid} has no numeric working set: {working_set!r}",
        )
        shared = counts[pid] > 1
        expected = "Shared" if shared else working_set
        lifecycle.require(
            ram == expected,
            f"{title} has Renderer RAM {ram!r}, expected {expected!r} for PID {pid}",
        )
        observations[title] = {
            "url": urls[title],
            "renderer_pid": int(pid),
            "renderer_ram": ram,
            "process_working_set_mib": float(working_set),
            "shared": shared,
        }
    return observations


class TabMemory(quick_sleep.QuickSleep):
    def run(self, report):
        self.report = report
        self.launch()
        urls = {}
        for index, (name, host) in enumerate(PAGES.items()):
            if index:
                self.browser.key(self.frame, ord("T"), smoke.VK_CONTROL)
                self.blank_tab(self.frame)
            title = f"Lifecycle {name}"
            url = f"http://{host}:{self.server.server_port}/{name}"
            urls[title] = url
            self.browser.navigate(self.frame, url)
            self.wait(
                f"the {name} fixture",
                lambda: self.browser.state(self.frame)
                == (f"{title} \u2014 Astra", url),
            )

        hwnd = self.open_manager()
        try:
            script = ACCESS.replace("DIALOG_HANDLE", str(hwnd)).replace(
                "ASTRA_PID", str(self.browser.process.pid)
            )
            output = subprocess.run(
                ["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", script],
                check=True,
                stdout=subprocess.PIPE,
                timeout=REFRESH_TIMEOUT,
                creationflags=subprocess.CREATE_NO_WINDOW,
            )
            report.update(json.loads(output.stdout.decode("utf-8-sig")))
            screenshot = self.args.out / "task-manager.png"
            self.browser.capture(hwnd, smoke.PW_RENDERFULLCONTENT).save(screenshot)
            report["screenshot"] = {
                "file": screenshot.name,
                "sha256": hashlib.sha256(screenshot.read_bytes()).hexdigest(),
            }
            lifecycle.require(
                report["refreshed"], "No renderer or GPU CPU sample after refresh"
            )
            report["observations"] = attributed_renderers(report["sample"], urls)
            self.passed(
                "Tab renderer PIDs and memory agree with the refreshed process sample"
            )
        finally:
            self.close_manager(hwnd)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--out", type=Path, default=Path("out/tab-memory"))
    args = parser.parse_args()
    args.timeout = 10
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
                prefix="astra-tab-memory-", ignore_cleanup_errors=True
            ) as root,
            lifecycle.fixtures() as server,
        ):
            test = TabMemory(args, Path(root) / "profile", server)
            report["checks"] = test.checks
            try:
                test.run(report)
                test.close_fixtures()
                report["status"] = "passed"
            finally:
                if test.browser:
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
