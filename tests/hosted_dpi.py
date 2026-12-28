"""Verify native Astra startup at two real scales on a disposable Windows desktop."""

import ctypes
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import time
from types import SimpleNamespace
from unittest.mock import patch

from frame_effects_live import FrameBrowser, exercise, physical_pixels
from hosted_display import Preferences, Unavailable, hosted
from modal_dpi_live import has_scaled, monitor_bounds
from monitor_dpi_live import reference_dpis
from permissions_live import HostedPermissionInput
from resize_viewports_live import install_viewport_probe
from smoke import Smoke, SmokeFailure, loopback_fixture
from web_motion_live import HOSTED_INPUT_DESKTOP, require_input_desktop, require_no_startup_error
from wizard import disposable_workspace


SETTINGS_CASE = "modal_dpi_live"
ROOMY_DISPLAY = (1920, 1080)


def display():
    user = ctypes.WinDLL("user32", use_last_error=True)
    with physical_pixels():
        monitors = monitor_bounds(user)
        if len(monitors) != 1:
            raise Unavailable("Changing scale requires a disposable session with exactly one Windows display")
        monitor, bounds = next(iter(monitors.items()))
        return bounds, reference_dpis(user, monitors)[monitor]


def wait_for_display(bounds, dpi=None, *, timeout=10):
    deadline = time.monotonic() + timeout
    previous = None
    consecutive = 0
    while True:
        actual = display()
        actual_bounds, actual_dpi = actual
        if actual_bounds == bounds and (dpi is None or actual_dpi == dpi):
            consecutive = consecutive + 1 if actual == previous else 1
            if consecutive >= 3:
                return actual
        else:
            consecutive = 0
        if time.monotonic() >= deadline:
            expected_dpi = "a stable DPI" if dpi is None else f"{dpi} DPI"
            raise Unavailable(
                f"Windows reported {actual_bounds} at {actual_dpi} DPI while waiting for "
                f"{bounds} at {expected_dpi}"
            )
        previous = actual
        time.sleep(0.25)


def display_settings(mode, *arguments):
    settings = Path(__file__).with_name("hosted_dpi_settings.ps1").resolve()
    command = ["powershell.exe", "-NoProfile", "-NonInteractive", "-File", str(settings)]
    try:
        process = subprocess.run(
            [*command, "-Mode", mode, *arguments], capture_output=True, text=True,
            errors="replace", timeout=23, check=False,
        )
    except subprocess.TimeoutExpired as error:
        raise Unavailable(f"Windows Display settings ({mode}) timed out") from error
    if process.returncode:
        detail = process.stderr.strip() or process.stdout.strip()
        raise Unavailable(f"Windows Display settings ({mode}) did not complete. {detail}")
    return process.stdout.strip()


def select_scale(mode, preferred=150):
    allowed = {"100"} if mode == "restore" else {"125", "150"}
    percent = display_settings(mode, "-PreferredScale", str(preferred))
    if percent not in allowed:
        raise Unavailable(f"Windows Display scale selection ({mode}) returned {percent!r}")
    return int(percent)


def set_resolution(width, height):
    display_settings("resolution", "-Width", str(width), "-Height", str(height))


def run_frame(exe, digest, out):
    require_input_desktop()
    out.mkdir(parents=True, exist_ok=False)
    args = SimpleNamespace(exe=exe, out=out, timeout=20)
    report = {"sha256": digest, "desktop": HOSTED_INPUT_DESKTOP, "status": "failed"}
    clean_env = {name: value for name, value in os.environ.items() if not name.upper().startswith("WEBVIEW2_")}
    try:
        with physical_pixels(), disposable_workspace() as workspace, loopback_fixture() as server:
            install_viewport_probe(server)
            profile = workspace / "data"
            smoke = Smoke(args, profile, server)
            with patch.dict(os.environ, clean_env, clear=True):
                browser = FrameBrowser(exe, profile, out, server.server_port, args.timeout)
            try:
                smoke.browser = browser
                exercise(smoke, HostedPermissionInput(), report, dpi_only=True)
            except SmokeFailure:
                require_no_startup_error(browser)
                raise
            finally:
                with server.lock:
                    report["fixture_document_requests"] = server.documents["one"]
                    report["fixture_ready_callbacks"] = server.ready["one"]
                    samples = server.viewport_samples["one"]
                    report["last_viewport"] = samples[max(samples)] if samples else None
                browser.cleanup()
        require_input_desktop()
        report["status"] = report["dpi"]["status"]
        return report
    except (OSError, RuntimeError, subprocess.SubprocessError) as error:
        report["error"] = str(error)
        raise
    finally:
        (out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        print(json.dumps({"hosted_frame_dpi": report}), flush=True)


def run_settings(exe, digest, out, dpi):
    process = subprocess.run(
        [sys.executable, "-B", "tests/isolated_checks.py", "--exe", str(exe), "--out", str(out),
         "--seconds", "30", SETTINGS_CASE],
        timeout=40, check=False,
    )
    summary = json.loads((out / "summary.json").read_text(encoding="utf-8"))
    case = summary["cases"].get(SETTINGS_CASE, {})
    if process.returncode != 1 or case.get("exit") != 2:
        log = out / f"{SETTINGS_CASE}.log"
        detail = log.read_text(encoding="utf-8", errors="replace")[-1200:] if log.is_file() else ""
        raise RuntimeError(f"The {dpi} DPI Settings probe did not complete. {case!r} {detail}")
    evidence = json.loads((out / SETTINGS_CASE / "results.json").read_text(encoding="utf-8"))
    if summary["sha256"] != digest or evidence["sha256"] != digest:
        raise RuntimeError(f"The {dpi} DPI Settings probe did not use the exact candidate")
    return evidence


def run_candidate(exe, digest, out, bounds, dpi):
    wait_for_display(bounds, dpi)
    frame = run_frame(exe, digest, out / "frame_dpi_live")
    settings_probe = run_settings(exe, digest, out / "isolated", dpi)
    native = frame["dpi"]
    frame_layout = native["initial_layout"]
    viewport = native["initial_viewport"]
    settings = settings_probe["initial"]["settled"]
    mixed = native["mixed_dpi"]
    # The frame sample is still in memory. The Settings sample crossed a JSON boundary.
    expected_frame_display = {"monitor_rect": tuple(bounds), "effective_dpi": dpi, "origin": True}
    expected_settings_display = {"rect": list(bounds), "effective_dpi": dpi, "origin": True}
    if mixed["references"] != [expected_frame_display] or settings_probe["monitors"] != [expected_settings_display]:
        raise RuntimeError(
            f"Windows did not corroborate the expected display {bounds} at {dpi} DPI. "
            f"Frame references: {mixed['references']!r}. Settings references: {settings_probe['monitors']!r}."
        )
    if (
        native["status"] != "verified"
        or frame["fixture_document_requests"] < 1 or frame["fixture_ready_callbacks"] < 1
        or mixed["status"] != "unverified" or settings_probe["status"] != "unverified"
        or mixed["moves"] or settings_probe["moves"]
        or frame_layout["dpi"] != dpi or settings["dpi"] != dpi
        or not frame_layout["on_monitor"] or not settings["on_monitor"]
        or not settings["controls_usable"] or settings_probe["reset_and_closed"] is not True
        or abs(viewport["scale"] - dpi / 96) > 0.001
    ):
        raise RuntimeError(f"Astra and Windows did not corroborate the requested {dpi} DPI in {out}")
    wait_for_display(bounds, dpi)
    return {
        "dpi": dpi, "frame": frame_layout, "viewport": viewport, "settings": settings,
        "frame_desktop": frame["desktop"], "fixture_document_requests": frame["fixture_document_requests"],
    }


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


def measure_scales(exe, digest, out, bounds, initial_dpi, result):
    result["baseline"] = run_candidate(exe, digest, out / "baseline", bounds, initial_dpi)
    width, height = bounds[2] - bounds[0], bounds[3] - bounds[1]
    preferred = 125 if width < 1280 or height < 900 else 150
    selected = None
    try:
        selected = select_scale("elevated", preferred)
        result["selected_scale_percent"] = selected
        result["elevated"] = run_candidate(exe, digest, out / "elevated", bounds, 96 * selected // 100)
        verify_scaling(result["baseline"], result["elevated"])
    finally:
        result["restored_to_96_dpi"] = False
        try:
            if selected is None:
                # Selection can fail after Windows accepts it. Check the reference
                # before deciding that no restoration is needed.
                try:
                    wait_for_display(bounds, initial_dpi, timeout=2)
                except Unavailable:
                    select_scale("restore")
            else:
                select_scale("restore")
            wait_for_display(bounds, initial_dpi)
        except (OSError, RuntimeError, subprocess.SubprocessError) as error:
            raise RuntimeError(f"Could not confirm restoration of Windows display scaling: {error}") from error
        result["restored_to_96_dpi"] = True


def measure_display(root, exe, digest, out, result):
    require_input_desktop()
    Preferences()
    sys.path.insert(0, str(root / "benchmarks"))
    from runner import Browser, Unsupported, verify_profile_policy

    try:
        verify_profile_policy(Browser("Astra", exe, ""))
    except Unsupported as error:
        raise Unavailable(str(error)) from error
    result["webview_profile_policy_checked"] = True

    original, initial_dpi = display()
    result["original_display_bounds"] = original
    result["initial_display_dpi"] = initial_dpi
    if initial_dpi != 96:
        raise Unavailable(f"The disposable display starts at {initial_dpi} DPI. The baseline requires 96 DPI.")
    left, top, right, bottom = original
    width, height = right - left, bottom - top
    resize = width < 1280 or height < 900
    bounds = original
    try:
        if resize:
            room_width, room_height = ROOMY_DISPLAY
            bounds = left, top, left + room_width, top + room_height
            try:
                set_resolution(room_width, room_height)
                wait_for_display(bounds, initial_dpi)
            except Unavailable as error:
                # The runner may offer an elevated scale at its existing resolution.
                bounds, _ = display()
                result["resolution_setup_reason"] = str(error)
        wait_for_display(bounds, initial_dpi)
        result["display_bounds"] = bounds
        measure_scales(exe, digest, out, bounds, initial_dpi, result)
    finally:
        result["restored_original_display"] = False
        try:
            if resize and display()[0] != original:
                set_resolution(width, height)
            _, current_dpi = wait_for_display(original)
            if current_dpi != initial_dpi:
                select_scale("restore")
            wait_for_display(original, initial_dpi)
        except (OSError, RuntimeError, subprocess.SubprocessError) as error:
            raise RuntimeError(f"Could not confirm restoration of the original Windows display: {error}") from error
        result["restored_original_display"] = True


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
        "scope": "Clean launches on one Windows display at stock and elevated effective DPI. "
                 "Frame on the hosted input desktop, Settings tab on a separate non-input desktop.",
        "status": "failed",
        "mixed_monitor_transitions": "unverified",
    }
    try:
        measure_display(root, exe, digest, out, result)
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
