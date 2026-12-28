"""Check Astra's GPU and memory dialog and its live preview cache counts.

    python -B tests/gpu_memory.py --exe target/release/astra.exe --out out/gpu-memory

Uses a disposable profile, loopback fixtures, and only process-owned windows.
"""

import argparse
import ctypes
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile
from contextlib import contextmanager
import shutil
import time

from features import FeatureRun
from smoke import SmokeFailure, VK_CONTROL, VK_SHIFT, WM_GETTEXT, loopback_fixture


DIALOG_TITLE = "GPU and memory"
WM_GETTEXTLENGTH = 0x000E
VK_TAB = 0x09


def cache_stats(report):
    stats = {}
    for label in ("Previews", "Icons"):
        row = re.search(
            rf"^{label} +([0-9]+) entr(?:y|ies) · ([0-9]+) bytes$", report, re.M
        )
        if not row:
            raise SmokeFailure(f"The report did not show {label} entry and byte counts")
        entries, byte_count = map(int, row.groups())
        if entries and not byte_count:
            raise SmokeFailure(f"Inconsistent {label} entry and byte counts: {row[0]}")
        stats[label] = {"entries": entries, "bytes": byte_count}
    return stats


def hardware_adapters(report):
    if "Graphics adapter (DXGI)" not in report:
        raise SmokeFailure("The report is missing the DXGI section")
    names = re.findall(
        r"^([^\n]+)\nDedicated (?:VRAM|video memory) [0-9]+ MiB • "
        r"shared system memory limit [0-9]+ MiB$",
        report,
        re.M,
    )
    if not names:
        raise SmokeFailure("The DXGI section did not identify a hardware adapter")
    return names


def codec_estimates(report):
    if (
        "WebView2 file decoding estimates" not in report
        or "4K60 (3840 × 2160 at 60 fps)" not in report
        or "cannot confirm hardware decoding" not in report.lower()
    ):
        raise SmokeFailure(
            "The report did not show the estimated WebView2 4K60 decoding capabilities"
        )
    estimates = {}
    value = r"(Yes|No|Unknown)"
    for codec in ("AV1", "VP9"):
        row = re.search(
            rf"^{codec} +Supported {value} +Smooth {value} +Power efficient {value}$",
            report,
            re.M,
        )
        if not row:
            raise SmokeFailure(
                f"The decoding estimates did not show a complete {codec} row"
            )
        estimates[codec] = dict(
            zip(("supported", "smooth", "power_efficient"), row.groups())
        )
    for tag in ("hvc1", "hev1"):
        for profile in ("Main (8-bit)", "Main 10 (10-bit)"):
            name = f"{tag} {profile}"
            rows = report.partition(f"\n{name}\n")[2].splitlines()
            estimates[name] = {}
            for index, mode in enumerate(("File", "Media Source (MSE)")):
                line = rows[index].strip() if len(rows) > index else ""
                row = re.fullmatch(
                    rf"{re.escape(mode)} +Supported {value} +Smooth {value} +Power efficient {value}",
                    line,
                )
                if not row:
                    raise SmokeFailure(f"Missing {name} {mode} estimates")
                estimates[name][mode] = dict(
                    zip(("supported", "smooth", "power_efficient"), row.groups())
                )
    for section in ("Direct3D 12", "DirectComposition", "Page graphics · WebView2"):
        if section not in report:
            raise SmokeFailure(f"Missing GPU diagnostics section {section}")
    return estimates


class GpuMemoryRun(FeatureRun):
    def snapshot(self):
        self.press(ord("G"), VK_CONTROL, VK_SHIFT)
        dialog = self.dialog(DIALOG_TITLE)
        edit = self.wait(
            "GPU and memory report control", lambda: self.child(dialog, "Edit")
        )
        length = self.scalar(edit, WM_GETTEXTLENGTH)
        if not 0 < length <= 32_768:
            raise SmokeFailure(f"Unexpected GPU and memory report length: {length}")
        buffer = ctypes.create_unicode_buffer(length + 1)
        self.browser.send(edit, WM_GETTEXT, len(buffer), buffer)
        return dialog, buffer.value.replace("\r\n", "\n")

    def verify(self, evidence):
        with self.session("loopback"):
            screenshot = self.args.out / "gpu-memory.png"
            dialog, report = self.snapshot()
            evidence["initial_report"] = report
            try:
                initial = cache_stats(report)
                evidence["initial_cache"] = initial
                if initial["Previews"]["entries"] != 0:
                    raise SmokeFailure(
                        "The preview cache was populated before opening a second tab"
                    )
            except SmokeFailure:
                self.capture(dialog, screenshot)
                raise
            self.close_dialog(dialog)

            self.press(ord("T"), VK_CONTROL)
            self.wait(
                "new tab with empty address",
                lambda: self.browser.state(self.frame) == ("New tab — Astra", ""),
            )
            self.browser.navigate(self.frame, self.fixture.url("two"))
            self.wait(
                "second loaded loopback page",
                lambda: self.fixture.beacons("two") > 0
                and self.browser.state(self.frame)
                == ("Astra Fixture Two — Astra", self.fixture.url("two")),
            )
            self.press(VK_TAB, VK_CONTROL)
            self.wait(
                "first loopback tab selected again",
                lambda: self.browser.state(self.frame)
                == ("Astra Fixture One — Astra", self.fixture.url("one")),
            )
            evidence["loopback_beacons"] = {
                page: self.fixture.beacons(page) for page in ("one", "two")
            }

            # Opening the dialog takes a snapshot. Reopen it if the thumbnail
            # worker has not committed its result yet.
            snapshots = evidence["cache_after_switch"] = []
            deadline = time.monotonic() + self.args.timeout
            while True:
                dialog, report = self.snapshot()
                evidence["dialog_report"] = report
                try:
                    stats = cache_stats(report)
                    snapshots.append(stats)
                    resident = re.search(
                        r"^Private working set( \(partial\))? +([\d.]+) MiB across (\d+)/(\d+) listed processes$",
                        report, re.M,
                    )
                    if not resident or not (0 < int(resident[3]) <= int(resident[4])):
                        raise SmokeFailure("Private working set lacks process coverage")
                    if (int(resident[3]) < int(resident[4])) != bool(resident[1]):
                        raise SmokeFailure("Incomplete process coverage was not labelled accurately")
                    if "GPU process " not in report or "Renderers " not in report:
                        raise SmokeFailure("Missing private working set by process role")
                    evidence["private_resident_mib"] = float(resident[2])
                    evidence["hardware_adapters"] = hardware_adapters(report)
                    evidence["codec_estimates"] = codec_estimates(report)
                    if stats["Previews"]["entries"]:
                        break
                    if time.monotonic() >= deadline:
                        raise SmokeFailure(
                            "No preview was cached after switching loaded tabs"
                        )
                except SmokeFailure:
                    self.capture(dialog, screenshot)
                    raise
                self.close_dialog(dialog)
                time.sleep(0.15)
            self.capture(dialog, screenshot)
            self.close_dialog(dialog)


@contextmanager
def profile():
    # Some WebView2 subprocesses release their file handles just after the
    # frame exits. Retry only this run's disposable root, never mask residue.
    root = Path(tempfile.mkdtemp(prefix="astra-gpu-memory-"))
    try:
        yield root
    finally:
        for attempt in range(31):
            try:
                shutil.rmtree(root)
                break
            except OSError:
                if attempt == 30:
                    raise
                time.sleep(0.05)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=Path("out/gpu-memory"))
    parser.add_argument("--timeout", type=float, default=12)
    args = parser.parse_args()
    args.exe = args.exe.resolve()
    if sys.platform != "win32" or not args.exe.is_file():
        parser.error("Run on Windows with an existing Astra executable")
    if not 0 < args.timeout < float("inf"):
        parser.error("--timeout must be positive and finite")
    args.out.mkdir(parents=True, exist_ok=True)
    report = {
        "executable": str(args.exe),
        "sha256": hashlib.sha256(args.exe.read_bytes()).hexdigest(),
        "checks": {},
    }
    try:
        with (
            profile() as temp,
            loopback_fixture() as server,
        ):
            GpuMemoryRun(args, server, Path(temp)).verify(report["checks"])
        report["status"] = "passed"
    except (OSError, SmokeFailure, subprocess.SubprocessError) as error:
        report.update(status="failed", failure=str(error))
    result = json.dumps(report, indent=2)
    (args.out / "results.json").write_text(result + "\n", encoding="utf-8")
    print(result)
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
