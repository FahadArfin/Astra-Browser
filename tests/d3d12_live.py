"""Check Astra's D3D12 driver queries and reuse in two live GPU reports.

    python -B tests/d3d12_live.py --exe target/release/astra.exe

Requires Windows and a D3D12 video adapter. Leaves the playback backend alone.
"""

import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys

from gpu_memory import GpuMemoryRun, profile
from smoke import SmokeFailure, loopback_fixture


def adapters(report):
    section = report.partition("Graphics adapter (DXGI)\n")[2]
    found = {}
    for block in re.split(r"(?m)^Logical adapter ", section)[1:]:
        ordinal, _, body = block.partition("\n")
        if not ordinal.isdecimal() or ordinal in found:
            raise SmokeFailure("Invalid DXGI adapter ordinal")
        lines = [line.strip() for line in body.splitlines()]
        header = next((line for line in lines if line.startswith("Direct3D 12 • ")), "")
        if not header:
            raise SmokeFailure(f"Missing D3D12 status for adapter {ordinal}")
        item = found[ordinal] = {"name": lines[0], "status": header}
        age = re.search(r"(?m)^ +D3D12 probe attempted (\d+) s ago$", body)
        if age:
            item["age_seconds"] = int(age[1])
        if "D3D12 hardware decode • node 0 • playback unverified" not in lines:
            continue
        if not re.fullmatch(
            r"Direct3D 12 • feature level (11_[01]|12_[012]) supported • capability only",
            header,
        ):
            raise SmokeFailure(f"Missing D3D12 feature level on adapter {ordinal}")
        matrix = item["decode"] = {}
        for height, rate, aligned in ((1080, 8, 1088), (2160, 40, 2176)):
            for fmt, codecs in (
                ("8-bit NV12", ("AV1", "VP9", "H.264", "HEVC")),
                ("10-bit P010", ("AV1", "VP9", "HEVC")),
            ):
                prefix = f"{height}p60 at {rate} Mbps • {fmt} • "
                rows = [line[len(prefix):] for line in lines if line.startswith(prefix)]
                if len(rows) != 1 or len(rows[0].split(" • ")) != len(codecs):
                    raise SmokeFailure(f"Incomplete or duplicate D3D12 row for {height}p {fmt}")
                for codec, cell in zip(codecs, rows[0].split(" • ")):
                    match = re.fullmatch(
                        rf"{re.escape(codec)} (no|unknown|yes(?: \[R\])?(?: \[{aligned} rows\])?)",
                        cell,
                    )
                    if not match:
                        raise SmokeFailure(f"Invalid {height}p {fmt} {codec} capability")
                    matrix[f"{height}p60 {fmt} {codec}"] = match[1]
    if not found:
        raise SmokeFailure("No live DXGI hardware adapter report")
    return found


def snapshot(run):
    dialog, report = run.snapshot()
    try:
        return adapters(report)
    finally:
        run.close_dialog(dialog)


def verify(run, evidence):
    with run.session("loopback"):
        first = evidence["initial"] = snapshot(run)
        candidates = [
            key for key, item in first.items()
            if "age_seconds" not in item
            and "decode" in item
            and "unknown" not in item["decode"].values()
            and any(value.startswith("yes") for value in item["decode"].values())
        ]
        if not candidates:
            raise SmokeFailure("No fresh, complete D3D12 video matrix with a supported stream")
        second = evidence["refresh"] = snapshot(run)
        for key in candidates:
            item = second.get(key, {})
            age = item.get("age_seconds")
            if age is None or not 0 <= age <= 60:
                raise SmokeFailure(f"No cached D3D12 probe for adapter {key}")
            if any(item.get(k) != first[key][k] for k in ("name", "status", "decode")):
                raise SmokeFailure(f"D3D12 capability changed during reuse for adapter {key}")
        evidence["verified_adapters"] = candidates


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=Path("out/d3d12-live"))
    parser.add_argument("--timeout", type=float, default=12)
    args = parser.parse_args()
    args.exe = args.exe.resolve()
    if sys.platform != "win32" or not args.exe.is_file():
        parser.error("Run on Windows with an existing Astra executable")
    if not 0 < args.timeout < float("inf"):
        parser.error("--timeout must be positive and finite")
    args.out.mkdir(parents=True, exist_ok=True)
    with args.exe.open("rb") as binary:
        evidence = {"sha256": hashlib.file_digest(binary, "sha256").hexdigest()}
    try:
        with profile() as temp, loopback_fixture() as server:
            verify(GpuMemoryRun(args, server, temp), evidence)
        evidence["status"] = "passed"
    except (OSError, SmokeFailure, subprocess.SubprocessError) as error:
        evidence.update(status="failed", failure=str(error))
    result = json.dumps(evidence, indent=2)
    (args.out / "results.json").write_text(result + "\n", encoding="utf-8")
    print(result)
    return int(evidence["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
