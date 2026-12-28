"""Verify native Astra startup at two real scales on a disposable Windows desktop."""

import ctypes
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import time

from frame_effects_live import physical_pixels
from hosted_display import Preferences, Unavailable, hosted
from modal_dpi_live import has_scaled, monitor_bounds
from monitor_dpi_live import reference_dpis


CASES = ("frame_dpi_live", "modal_dpi_live")


def display():
    user = ctypes.WinDLL("user32", use_last_error=True)
    with physical_pixels():
        monitors = monitor_bounds(user)
        if len(monitors) != 1:
            raise Unavailable("Changing scale requires a disposable session with exactly one Windows display")
        monitor, bounds = next(iter(monitors.items()))
        return bounds, reference_dpis(user, monitors)[monitor]


def wait_for_dpi(bounds, dpi):
    deadline = time.monotonic() + 10
    consecutive = 0
    while True:
        actual_bounds, actual_dpi = display()
        if actual_bounds != bounds:
            raise Unavailable(f"The Windows display bounds changed from {bounds} to {actual_bounds}")
        consecutive = consecutive + 1 if actual_dpi == dpi else 0
        if consecutive >= 3:
            return
        if time.monotonic() >= deadline:
            raise Unavailable(f"Windows reported {actual_dpi} DPI while waiting for {dpi} DPI")
        time.sleep(0.25)


def select_scale(mode):
    settings = Path(__file__).with_name("hosted_dpi_settings.ps1").resolve()
    process = subprocess.run(
        ["powershell.exe", "-NoProfile", "-NonInteractive", "-File", str(settings), "-Mode", mode],
        capture_output=True, text=True, errors="replace", timeout=23, check=False,
    )
    allowed = {"100"} if mode == "restore" else {"125", "150"}
    percent = process.stdout.strip()
    if process.returncode or percent not in allowed:
        detail = process.stderr.strip() or process.stdout.strip()
        raise Unavailable(f"Windows Display scale selection ({mode}) did not complete. {detail}")
    return int(percent)


def run_candidate(exe, digest, out, bounds, dpi):
    wait_for_dpi(bounds, dpi)
    process = subprocess.run(
        [sys.executable, "-B", "tests/isolated_checks.py", "--exe", str(exe), "--out", str(out),
         "--seconds", "30", *CASES],
        timeout=70, check=False,
    )
    summary = json.loads((out / "summary.json").read_text(encoding="utf-8"))
    if (
        set(summary["cases"]) != set(CASES)
        or process.returncode != 1
        or any(summary["cases"][name]["exit"] != 2 for name in CASES)
    ):
        diagnostics = {
            name: (out / f"{name}.log").read_text(encoding="utf-8", errors="replace")[-1200:]
            for name in CASES if (out / f"{name}.log").is_file()
        }
        raise RuntimeError(f"The {dpi} DPI probes did not complete. {summary['cases']!r} {diagnostics!r}")

    frame, modal = (
        json.loads((out / name / "results.json").read_text(encoding="utf-8")) for name in CASES
    )
    if not all(result["sha256"] == digest for result in (summary, frame, modal)):
        raise RuntimeError(f"The {dpi} DPI probes did not use the exact candidate")

    native = frame["dpi"]
    frame_layout = native["initial_layout"]
    viewport = native["initial_viewport"]
    settings = modal["initial"]["settled"]
    mixed = native["mixed_dpi"]
    expected_frame_display = {"monitor_rect": list(bounds), "effective_dpi": dpi, "origin": True}
    expected_modal_display = {"rect": list(bounds), "effective_dpi": dpi, "origin": True}
    if (
        native["status"] != "verified"
        or mixed["status"] != "unverified" or modal["status"] != "unverified"
        or mixed["references"] != [expected_frame_display] or mixed["moves"]
        or modal["monitors"] != [expected_modal_display] or modal["moves"]
        or frame_layout["dpi"] != dpi or settings["dpi"] != dpi
        or not frame_layout["on_monitor"] or not settings["on_monitor"]
        or not settings["controls_usable"] or modal["canceled"] is not True
        or abs(viewport["scale"] - dpi / 96) > 0.001
    ):
        raise RuntimeError(f"Astra and Windows did not corroborate the requested {dpi} DPI in {out}")
    wait_for_dpi(bounds, dpi)
    return {"dpi": dpi, "frame": frame_layout, "viewport": viewport, "settings": settings}


def verify_scaling(baseline, elevated):
    before, after = baseline["frame"], elevated["frame"]
    baseline_span = before["address_font"]["span_px"]
    elevated_span = after["address_font"]["span_px"]
    # The native font's 14-DIP height is rounded to the nearest physical pixel.
    height = (14 * elevated["dpi"] + 48) // 96
    if (
        abs(elevated_span - baseline_span * height / 14) > 8
        or elevated_span <= baseline_span
        or after["edit_height"] <= before["edit_height"]
        or after["caption_hits"] != before["caption_hits"]
        or not has_scaled(baseline["settings"], elevated["settings"])
    ):
        raise RuntimeError("The native address font, frame, or Settings controls did not scale as expected")


def main():
    if os.name != "nt" or not hosted(os.environ):
        raise SystemExit("DPI verification requires the opt-in GitHub-hosted Windows display job")
    version = sys.getwindowsversion()
    if version.platform_version[2] != 20348 or version.product_type != 3:
        raise SystemExit("DPI verification requires the Windows Server 2022 image")
    root = Path(__file__).resolve().parents[1]
    if root != Path.cwd().resolve() or root != Path(os.environ["GITHUB_WORKSPACE"]).resolve(strict=True):
        raise SystemExit("Run DPI verification from the trusted Actions checkout")
    exe = root / "candidate/astra.exe"
    if exe.resolve(strict=True) != exe or not exe.is_file():
        raise SystemExit("DPI verification requires the extracted exact candidate")
    with exe.open("rb") as binary:
        digest = hashlib.file_digest(binary, "sha256").hexdigest()
    if digest != os.environ["ASTRA_BUILD_SHA256"]:
        raise SystemExit("The candidate changed after artifact verification")

    out = root / "out/desktop/dpi"
    out.mkdir(parents=True, exist_ok=False)
    result = {
        "sha256": digest,
        "commit": os.environ["GITHUB_SHA"],
        "scope": "Separate clean launches on a single Windows display at stock and elevated effective DPI.",
        "status": "failed",
        "mixed_monitor_transitions": "unverified",
    }
    try:
        Preferences()  # Confirm a desktop in an interactive session before opening Windows Settings.
        bounds, initial_dpi = display()
        result["display_bounds"] = bounds
        result["initial_display_dpi"] = initial_dpi
        if initial_dpi != 96:
            raise Unavailable(f"The disposable display starts at {initial_dpi} DPI. The baseline requires 96 DPI.")
        result["baseline"] = run_candidate(exe, digest, out / "baseline", bounds, initial_dpi)
        selected = None
        try:
            selected = select_scale("elevated")
            result["selected_scale_percent"] = selected
            result["elevated"] = run_candidate(exe, digest, out / "elevated", bounds, 96 * selected // 100)
            verify_scaling(result["baseline"], result["elevated"])
        finally:
            result["restored_to_96_dpi"] = False
            try:
                if selected is not None or display() != (bounds, initial_dpi):
                    select_scale("restore")
                wait_for_dpi(bounds, initial_dpi)
            except (OSError, RuntimeError, subprocess.SubprocessError) as error:
                raise RuntimeError(f"Could not confirm restoration of Windows display scaling: {error}") from error
            result["restored_to_96_dpi"] = True
        result["status"] = "verified"
    except Unavailable as error:
        result.update(status="unverified", reason=str(error))
    except (OSError, RuntimeError, KeyError, TypeError, ValueError, subprocess.SubprocessError) as error:
        result["reason"] = str(error)
    finally:
        (out / "results.json").write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
        print(json.dumps(result), flush=True)
    return {"verified": 0, "failed": 1, "unverified": 2}[result["status"]]


if __name__ == "__main__":
    sys.exit(main())
