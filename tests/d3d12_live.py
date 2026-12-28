"""Check Astra's D3D12 driver queries, reuse, and host memory in two live GPU reports.

    python -B tests/d3d12_live.py --exe target/release/astra.exe

Requires Windows and a D3D12 video adapter. Use --require-d3d11-rendering
and --require-unloaded-runtime on a machine configured for both checks.
Use --require-decoder-heap-estimates to observe a driver heap estimate.
Use --require-heap-residency to verify a native residency and eviction attempt.
"""

import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys

from features import powershell
from gpu_memory import GpuMemoryRun
from smoke import SmokeFailure, loopback_fixture
from wizard import disposable_workspace


def decoder_heap_estimates(lines, matrix, ordinal, required):
    heading = "D3D12 decoder heap estimates • node 0 • 8-bit NV12"
    footer = "Driver estimates for the decoder heap only. Output textures and process memory are separate."
    expected = [
        (f"{height}p60 {codec}", f"{height}p60 at {rate} Mbps • {codec} • {slots} picture slots • ")
        for height, rate in ((1080, 8), (2160, 40))
        for codec, slots in (("AV1", 11), ("H.264", 16))
        if matrix[f"{height}p60 8-bit NV12 {codec}"].startswith("yes")
    ]
    if heading not in lines:
        if required and expected:
            raise SmokeFailure(f"Missing D3D12 decoder heap estimates on adapter {ordinal}")
        return {}
    if not expected or lines.count(heading) != 1 or lines.count(footer) != 1:
        raise SmokeFailure(f"Unexpected or duplicate D3D12 decoder heap section on adapter {ordinal}")
    rows = lines[lines.index(heading) + 1:lines.index(footer)]
    if len(rows) != len(expected):
        raise SmokeFailure(f"Incomplete or extra D3D12 decoder heap rows on adapter {ordinal}")
    estimates = {}
    for (key, prefix), row in zip(expected, rows):
        if not row.startswith(prefix):
            raise SmokeFailure(f"Invalid D3D12 decoder heap row for adapter {ordinal} {key}")
        value = row[len(prefix):]
        if value == "estimate unavailable":
            estimates[key] = None
            continue
        match = re.fullmatch(r"L0 ([0-9]{1,20}) bytes • L1 ([0-9]{1,20}) bytes", value)
        if not match or any(int(count) >= 2**64 for count in match.groups()):
            raise SmokeFailure(f"Invalid D3D12 decoder heap estimate for adapter {ordinal} {key}")
        estimates[key] = {"l0_bytes": int(match[1]), "l1_bytes": int(match[2])}
    return estimates


def heap_residency(lines, ordinal):
    prefix = "D3D12 heap residency • node 0 • 64 KiB • "
    usage_prefix = "DXGI local usage for Astra host (bytes) • "
    rows = [line for line in lines if line.startswith("D3D12 heap residency")]
    usage = [line[len(usage_prefix):] for line in lines if line.startswith(usage_prefix)]
    if len(rows) != 1 or not rows[0].startswith(prefix):
        raise SmokeFailure(f"Missing or invalid D3D12 heap residency on adapter {ordinal}")
    status = rows[0][len(prefix):]
    if status != "passed":
        if usage or not re.fullmatch(r"(?:skipped|unavailable) • .+", status):
            raise SmokeFailure(f"Invalid D3D12 heap residency status on adapter {ordinal}")
        return {"status": status}
    count = r"[0-9]{1,20}"
    match = len(usage) == 1 and re.fullmatch(
        rf"before ({count}) • resident ({count}|unavailable) • released ({count}|unavailable)",
        usage[0],
    )
    if not match or any(value.isdecimal() and int(value) >= 2**64 for value in match.groups()):
        raise SmokeFailure(f"Invalid D3D12 heap DXGI samples on adapter {ordinal}")
    return {
        "status": status,
        **{
            key: int(value) if value.isdecimal() else None
            for key, value in zip(("before_bytes", "resident_bytes", "released_bytes"), match.groups())
        },
    }


def adapters(report, require_decoder_heap_estimates=False):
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
        if re.fullmatch(
            r"Direct3D 12 • feature level (11_[01]|12_[012]) supported • capability only",
            header,
        ):
            prefix = "D3D12 memory architecture • "
            architecture = [line[len(prefix):] for line in lines if line.startswith(prefix)]
            if len(architecture) != 1 or not re.fullmatch(
                r"(?:node 0 • [1-9][0-9]* total • (?:discrete • local VRAM • non-local system RAM"
                r"|(?:cache-coherent )?UMA • local system RAM|unavailable)|unavailable)",
                architecture[0],
            ):
                raise SmokeFailure(f"Missing or invalid D3D12 memory architecture on adapter {ordinal}")
            item["memory_architecture"] = architecture[0]
            item["heap_residency"] = heap_residency(lines, ordinal)
        if "D3D12 hardware decode • node 0 • playback unverified" not in lines:
            continue
        if "memory_architecture" not in item:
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
        estimates = decoder_heap_estimates(lines, matrix, ordinal, require_decoder_heap_estimates)
        if estimates:
            item["decoder_heap_estimates"] = estimates
    if not found:
        raise SmokeFailure("No live DXGI hardware adapter report")
    return found


def host_modules(run):
    # Query only the test's own Astra process. Keep module paths out of the result.
    run.browser.ensure_running()
    pid = run.browser.process.pid
    return powershell(f"""
$astraTestProcess = Get-Process -Id {pid} -ErrorAction Stop
$astraTestProcess | Select-Object -ExpandProperty Modules -ErrorAction Stop |
    Where-Object ModuleName -in 'd3d12.dll', 'd3d12core.dll' |
    ForEach-Object {{ $_.ModuleName.ToLowerInvariant() }} |
    Sort-Object -Unique
""").splitlines()


def snapshot(run, observation):
    dialog, report = run.snapshot()
    try:
        # The app reads this Windows private working set before dispatching the
        # GPU worker. The second report therefore samples after the first probe.
        resident = re.search(r"(?m)^ +Host ([\d.]+) · Renderers ", report)
        if not resident or float(resident[1]) <= 0:
            raise SmokeFailure("No positive Astra host private working set in GPU report")
        observation["host_private_resident_mib_before_report_worker"] = float(resident[1])
        graphics = report.partition("Page graphics · WebView2\n")[2].splitlines()
        if len(graphics) >= 2 and graphics[0].startswith("WebGL 2 · "):
            renderer = graphics[1]
            observation["webgl_renderer"] = renderer
            observation["d3d11_webgl2_readback"] = bool(
                re.search(r"\b(?:Direct3D11|D3D11)\b", renderer, re.I)
                and graphics[0] == "WebGL 2 · likely hardware accelerated"
                and any(
                    re.fullmatch(r"WebGL 2 instanced draw and pixel readback +Passed", line)
                    for line in graphics[2:]
                )
            )
        return adapters(report, run.args.require_decoder_heap_estimates)
    finally:
        run.close_dialog(dialog)


def verify(run, evidence):
    with run.session("loopback"):
        before = host_modules(run)
        observations = evidence["host_observations"] = {
            "before_first_report": {"d3d12_modules": before},
            "initial": {},
            "refresh": {},
        }
        initial = observations["initial"]
        refresh = observations["refresh"]
        first = evidence["initial"] = snapshot(run, initial)
        initial["d3d12_modules_after_dialog"] = host_modules(run)
        candidates = [
            key for key, item in first.items()
            if "age_seconds" not in item
            and "decode" in item
            and "unknown" not in item["decode"].values()
            and any(value.startswith("yes") for value in item["decode"].values())
        ]
        if not candidates:
            raise SmokeFailure("No fresh, complete D3D12 video matrix with a supported stream")
        if all(first[key]["memory_architecture"].endswith("unavailable") for key in candidates):
            raise SmokeFailure("D3D12 memory architecture unavailable for all supported adapters")
        second = evidence["refresh"] = snapshot(run, refresh)
        refresh["d3d12_modules_after_dialog"] = host_modules(run)
        for key in candidates:
            item = second.get(key, {})
            age = item.get("age_seconds")
            if age is None or not 0 <= age <= 60:
                raise SmokeFailure(f"No cached D3D12 probe for adapter {key}")
            if any(
                item.get(k) != first[key][k]
                for k in ("name", "status", "memory_architecture", "heap_residency", "decode")
            ):
                raise SmokeFailure(f"D3D12 capability changed during reuse for adapter {key}")
            if item.get("decoder_heap_estimates") != first[key].get("decoder_heap_estimates"):
                raise SmokeFailure(f"D3D12 decoder heap estimates changed during reuse for adapter {key}")
        evidence["verified_adapters"] = candidates
        if run.args.require_decoder_heap_estimates and not any(
            estimate is not None
            for key in candidates
            for estimate in first[key].get("decoder_heap_estimates", {}).values()
        ):
            raise SmokeFailure("No D3D12 decoder heap estimate from a verified adapter")
        if run.args.require_heap_residency and not any(
            first[key]["heap_residency"]["status"] == "passed"
            and first[key]["heap_residency"]["resident_bytes"] is not None
            and first[key]["heap_residency"]["released_bytes"] is not None
            for key in candidates
        ):
            raise SmokeFailure("No verified adapter passed D3D12 heap residency with full DXGI samples")
        if run.args.require_d3d11_rendering and not all(
            item.get("d3d11_webgl2_readback") for item in (initial, refresh)
        ):
            raise SmokeFailure("Both reports must show D3D11 WebGL 2 hardware draw and readback")
        module_samples = (before, initial["d3d12_modules_after_dialog"],
                          refresh["d3d12_modules_after_dialog"])
        if run.args.require_unloaded_runtime and any("d3d12.dll" in row for row in module_samples):
            raise SmokeFailure("Astra host mapped d3d12.dll outside the GPU report worker")


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=Path("out/d3d12-live"))
    parser.add_argument("--timeout", type=float, default=12)
    parser.add_argument(
        "--require-decoder-heap-estimates", action="store_true",
        help="require complete AV1/H.264 NV12 heap rows and a driver byte estimate",
    )
    parser.add_argument(
        "--require-heap-residency", action="store_true",
        help="require native heap residency and eviction with three DXGI host usage samples",
    )
    parser.add_argument(
        "--require-d3d11-rendering", action="store_true",
        help="require hardware D3D11 WebGL 2 pixel readback in both reports",
    )
    parser.add_argument(
        "--require-unloaded-runtime", action="store_true",
        help="require d3d12.dll absent from the host outside the probe",
    )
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
        with disposable_workspace() as temp, loopback_fixture() as server:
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
