"""Check Astra's GPU and memory dialog and its live preview cache counts.

    python -B tests/gpu_memory.py --exe target/release/astra.exe --out out/gpu-memory

Uses a disposable profile, loopback fixtures, and only process-owned windows.
"""

import argparse
from contextlib import closing
import ctypes
import hashlib
import json
from pathlib import Path
import re
import sqlite3
import subprocess
import sys
import time

from features import FeatureRun
from smoke import SmokeFailure, VK_CONTROL, VK_SHIFT, WM_GETTEXT, loopback_fixture
from wizard import disposable_workspace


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


def native_address_painter(report, require_direct2d):
    counters = re.search(
        r"^Updates since opening +Direct2D hardware (\d+) · GDI (\d+)"
        r" · GDI fallback (\d+) · failed (\d+)$",
        report,
        re.M,
    )
    last = re.search(r"^Last visible update +([^\n]+)$", report, re.M)
    if not counters or not last:
        raise SmokeFailure("The report did not identify the native address painter")
    direct2d, gdi, fallback, failed = map(int, counters.groups())
    expected = "Direct2D hardware target" if require_direct2d else "GDI"
    if last[1] != expected or failed:
        raise SmokeFailure(f"Expected a completed {expected} address update, found {last[1]!r}: {counters[0]}")
    if require_direct2d and not direct2d:
        raise SmokeFailure("Performance mode did not complete a hardware Direct2D address draw")
    if not require_direct2d and (not gdi or direct2d or fallback):
        raise SmokeFailure("Balanced mode did not use its configured native GDI painter")
    return dict(direct2d=direct2d, gdi=gdi, fallback=fallback, failed=failed)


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


GPU_PROCESS_ROLES = ("WebView2 GPU (PID ", "WebRust2 Servo (PID ")
GPU_MEMORY_AMOUNT = r"(?:Unknown|≥?[0-9]+\.[0-9] MiB)"
GPU_PROCESS_ROW = re.compile(
    r"(?P<role>WebView2 GPU|WebRust2 Servo) \(PID (?P<pid>[1-9][0-9]*)\) +"
    rf"(?P<dedicated>{GPU_MEMORY_AMOUNT}) dedicated · "
    rf"(?P<shared>{GPU_MEMORY_AMOUNT}) shared"
)


def gpu_process_memory(report):
    processes = {}
    unavailable = "WebView2 GPU process counters unavailable."
    for line in report.splitlines():
        if not line.startswith(GPU_PROCESS_ROLES):
            continue
        match = GPU_PROCESS_ROW.fullmatch(line)
        if not match:
            raise SmokeFailure(f"Malformed GPU process memory row: {line!r}")
        pid = int(match["pid"])
        if pid in processes:
            raise SmokeFailure(f"Duplicate GPU process memory row for PID {pid}")
        process = {"pid": pid, "role": match["role"]}
        for kind in ("dedicated", "shared"):
            amount = match[kind]
            bound = amount.startswith("≥")
            mib = (
                None
                if amount == "Unknown"
                else float(amount.removeprefix("≥").removesuffix(" MiB"))
            )
            process[f"{kind}_mib"] = None if bound else mib
            process[f"{kind}_lower_bound_mib"] = mib if bound else None
        processes[pid] = process
    if bool(processes) == (unavailable in report.splitlines()):
        raise SmokeFailure("Expected GPU process memory rows or an unavailable status")
    return list(processes.values())


def desktop_composition(report):
    if (
        "Desktop composition (all apps)" not in report
        or "Desktop counters cannot identify a tab’s path or video frame rate." not in report
    ):
        raise SmokeFailure("The report is missing the desktop scope for composition statistics")
    if "DirectComposition statistics unavailable" in report:
        return {"status": "frame_unavailable"}
    if "DirectComposition · last completed desktop frame" not in report:
        raise SmokeFailure("The report did not describe its DirectComposition frame sample")
    if "Outstanding presents unavailable" in report:
        return {"status": "target_statistics_unavailable"}
    coverage = re.search(
        r"^Most outstanding presents on one target +([0-9]+) \(([0-9]+)/([0-9]+) targets sampled\)$",
        report, re.M,
    )
    timestamped = re.search(
        r"^Targets with a present timestamp in this desktop frame +([0-9]+)/([0-9]+)$",
        report, re.M,
    )
    if not coverage or not timestamped:
        raise SmokeFailure("The DirectComposition target coverage is missing")
    peak, sampled, targets = map(int, coverage.groups())
    present, sampled_again = map(int, timestamped.groups())
    if not 0 <= present <= sampled == sampled_again <= targets or sampled == 0:
        raise SmokeFailure("The DirectComposition target coverage counts do not agree")
    return {
        "status": "sampled_desktop_targets",
        "sampled": sampled,
        "targets": targets,
        "with_present_timestamp": present,
        "peak_outstanding_presents": peak,
    }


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
                if re.fullmatch(rf"{re.escape(mode)} +MP4 codec type unsupported", line):
                    estimates[name][mode] = dict(
                        supported="No", smooth="Unknown", power_efficient="Unknown",
                        mp4_type_unsupported=True,
                    )
                    continue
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
        prepare = seed_performance_profile if self.args.require_direct2d else None
        with self.session("loopback", prepare_profile=prepare):
            screenshot = self.args.out / "gpu-memory.png"
            dialog, report = self.snapshot()
            evidence["initial_report"] = report
            try:
                initial = cache_stats(report)
                evidence["initial_cache"] = initial
                evidence["native_address_updates"] = native_address_painter(
                    report, self.args.require_direct2d
                )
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
                    evidence["gpu_process_memory"] = gpu_process_memory(report)
                    evidence["desktop_composition"] = desktop_composition(report)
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


def seed_performance_profile(root):
    # The normal store restores this settings snapshot when the live DB is empty.
    directory = root / "profiles" / "Default"
    (directory / "WebView2").mkdir(parents=True)
    (root / ".astra-data-v1").touch()
    (directory / ".astra-profile-v1").touch()
    with closing(sqlite3.connect(directory / "session-backups.sqlite3")) as db, db:
        db.execute("PRAGMA user_version = 1")
        db.execute("CREATE TABLE snapshots (id INTEGER PRIMARY KEY, payload TEXT NOT NULL)")
        db.execute(
            "INSERT INTO snapshots VALUES (1, ?)",
            (json.dumps({"settings": {"mode": "Performance"}}),),
        )


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=Path("out/gpu-memory"))
    parser.add_argument("--timeout", type=float, default=12)
    parser.add_argument(
        "--require-direct2d", action="store_true",
        help="Use a disposable Performance profile and require hardware address painting",
    )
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
        "address_mode": "Performance" if args.require_direct2d else "Balanced",
        "checks": {},
    }
    try:
        with (
            disposable_workspace() as temp,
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
