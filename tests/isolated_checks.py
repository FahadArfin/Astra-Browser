"""Run short Astra checks in individual, non-input Windows desktops.

The parent owns a kill-on-close job per script. The child confirms its assigned
desktop. The dedicated hosted Edge input job may inherit the disposable VM's
input desktop. Only named fixtures are accepted. The public
TLS, public estimate, download, vendor URL reputation and installed browser
cases require an explicit selection.
"""

import argparse
from contextlib import nullcontext
import ctypes
from ctypes import wintypes as wt
import hashlib
import json
import os
from pathlib import Path
import re
import runpy
import sys
import time
import traceback

from isolated_desktop import run_on_desktop

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
SUITES = {
    "daily": ("login_persistence_live", "signin_popup_live", "upload_live",
              "middle_click_live", "middle_link_live", "side_nav_live"),
    "daily-accounts": ("passkeys_live", "password_saving_live", "permissions_origin_live", "notifications"),
    "daily-tabs": ("recover_live", "reclaim_guards", "travel_history_live", "wheel_live"),
    "daily-content": ("extension_panel_live", "printing_live", "pip_live", "auto_float"),
    "daily-display": ("gpu_memory_direct2d", "frame_effects_live", "frame_motion_live"),
}

CHECKS = {
    "d3d12_live": [],
    "d3d12_residency": [
        "--require-decoder-heap-estimates", "--require-heap-residency",
        "--require-d3d11-rendering", "--require-unloaded-runtime",
    ],
    "msaa_live": [],
    "tabs_live": [],
    "context_live": [],
    "travel_history_live": [],
    "visual": [],
    "titlebar": [],
    "signin_popup_live": [],
    "login_persistence_live": [],
    "upload_live": ["--test-file-upload", "--timeout", "6"],
    "middle_click_live": [],
    "middle_link_live": [],
    "passkey_ceremony_live": [],
    "side_nav_live": [],
    "notifications": [],
    "local_suggestions": [],
    "wizard": [],
    "pip_live": [],
    "unload_live": [],
    "developer_live": [],
    "printing_live": [],
    "origin_live": [],
    "credential_storage_live": [],
    "password_saving_live": [],
    "shortcuts_live": [],
    "performance_settings": ["--timeout", "8"],
    "closing": ["--timeout", "6"],
    "recover_live": [],
    "reddit_link_live": ["--reddit"],
    "servo_switch_live": ["--check-accounting"],
    "sidebar_live": [],
    "engine_live": [],
    "migrate_live": [],
    "reading_live": [],
    "appearance_live": [],
    "appearance_contrast": ["--require-high-contrast"],
    "guided_setup_live": [],
    "extension_panel_live": [],
    "password_manager_action_live": [],
    "tracker_preset_live": [],
    "eme_live": [],
    "eme_playback_live": [],
    "hevc_live": [],
    "site_isolation": [],
    "media_session_live": [],
    "media_session_astra": ["--astra-transport"],
    "media_session_keys": ["--request-media-keys"],
    "wheel_live": ["--isolated-desktop"],
    "content_filter": [],
    "feed_render": [],
    "feed_pacing_live": [],
    "chat_connection_live": [],
    "pressure_live": [],
    "secure_navigation_live": [],
    "video_link_live": [],
    "video_link_dislikes_live": [],
    "video_link_dislikes_public": [],
    "address_ops_live": ["--search-only"],
    "copy_clean_eligibility_live": [],
    "spellcheck_live": ["--spellcheck-only"],
    "reclaim_guards": [],
    "transfers": [],
    "auto_float": [],
    "adaptive_stream_live": [],
    "composition_resize_live": [],
    "download_continuity": ["--test-download-continuity", "--timeout", "7"],
    "download_close_race": ["--test-download-close-race", "--timeout", "10"],
    "download_restart": [],
    "frame_dpi_live": ["--dpi-only"],
    "modal_dpi_live": [],
    "frame_effects_live": [],
    "frame_motion_live": [],
    "reduced_motion_live": [],
    "web_motion_live": [],
    "web_motion_reduced": ["--require-reduced"],
    "gpu_memory": [],
    "gpu_memory_direct2d": ["--require-direct2d"],
    "hdr_playback": [],
    "ime_live": [],
    "media_controls": [],
    "native_tools": [],
    "network_activity_live": [],
    "tab_network_activity_live": [],
    "task_manager_sort": ["--task-manager-only"],
    "lazy_memory": ["--tabs", "300"],
    "task_actions": [],
    "quick_sleep": [],
    "origin_security_live": [],
    "origin_security_public": ["--public-https"],
    "passkeys_live": ["--passkeys-only"],
    "permissions_live": [],
    "permissions_origin_live": ["--isolated-origin-scope"],
    "renderer_sandbox_live": [],
    "roundtrip_chrome": ["--source-browser", "chrome", "--timeout", "12", "--observe-seconds", "3"],
    "roundtrip_edge": ["--source-browser", "edge", "--timeout", "12", "--observe-seconds", "3"],
    "scroll_gpu_live": [],
    "security_updates_live": [],
    "smartscreen_live": [],
    "smartscreen_demo_live": ["--vendor-url-demos"],
}

HOSTED_INTERFACE = {
    "titlebar": (35, "titlebar-result.json"),
    "tabs_live": (65, "results.json"),
    "sidebar_live": (35, "results.json"),
    "context_live": (25, "report.json"),
    "travel_history_live": (35, "report.json"),
}


def check_desktop():
    expected = os.environ["ASTRA_DIAGNOSTIC_DESKTOP"]
    user = ctypes.WinDLL("user32", use_last_error=True)
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.GetCurrentThreadId.restype = wt.DWORD
    user.GetThreadDesktop.argtypes = [wt.DWORD]
    user.GetThreadDesktop.restype = wt.HANDLE
    user.GetUserObjectInformationW.argtypes = [
        wt.HANDLE, ctypes.c_int, wt.LPVOID, wt.DWORD, ctypes.POINTER(wt.DWORD),
    ]
    handle = user.GetThreadDesktop(kernel.GetCurrentThreadId())
    out = ctypes.create_unicode_buffer(128)
    required = wt.DWORD()
    if not handle or not user.GetUserObjectInformationW(
        handle, 2, out, ctypes.sizeof(out), ctypes.byref(required),
    ):
        raise ctypes.WinError(ctypes.get_last_error())
    if not re.fullmatch(r"AstraTest[0-9a-f]{32}", expected) or out.value != expected:
        raise RuntimeError("The fixture did not inherit the isolated desktop")


def child(options, case):
    if not (options.hosted_edge_input or options.hosted_interface_input):
        check_desktop()
    os.chdir(ROOT)
    name = {
        "appearance_contrast": "appearance_live",
        "d3d12_residency": "d3d12_live",
        "upload_live": "transfers",
        "download_continuity": "transfers",
        "download_close_race": "transfers",
        "media_session_keys": "media_session_live",
        "media_session_astra": "media_session_live",
        "origin_security_public": "origin_security_live",
        "frame_dpi_live": "frame_effects_live",
        "gpu_memory_direct2d": "gpu_memory",
        "passkeys_live": "native_tools",
        "permissions_origin_live": "permissions_live",
        "reddit_link_live": "video_link_live",
        "roundtrip_chrome": "roundtrip",
        "roundtrip_edge": "roundtrip",
        "smartscreen_demo_live": "smartscreen_live",
        "spellcheck_live": "address_ops_live",
        "task_manager_sort": "features",
        "web_motion_reduced": "web_motion_live",
    }.get(case, case)
    script = HERE / f"{name}.py"
    sys.argv = [str(script), "--exe", str(options.exe), "--out", str(options.out / case), *CHECKS[case]]
    if options.hosted_edge_input:
        sys.argv.append("--hosted-edge-input")
    if options.hosted_interface_input:
        sys.argv.append("--hosted-display")
    with (options.out / f"{case}.log").open("x", encoding="utf-8") as log:
        sys.stdout = sys.stderr = log
        try:
            runpy.run_path(str(script), run_name="__main__")
        except SystemExit as error:
            if error.code is not None and not isinstance(error.code, int):
                print(error.code)
                return 1
            return error.code or 0
        except Exception:
            traceback.print_exc()
            return 1
        finally:
            sys.stdout = sys.__stdout__
            sys.stderr = sys.__stderr__
    return 0


def execute(desktop, options, case, profile_root=None):
    sys.path.insert(0, str(ROOT / "benchmarks"))
    from runner import Job, Windows

    cmd = [sys.executable, "-B", str(Path(__file__).resolve()), "--child", "--exe",
           str(options.exe), "--out", str(options.out), case]
    env = {**os.environ, "PYTHONUTF8": "1"}
    seconds = options.seconds
    if options.hosted_edge_input:
        cmd.append("--hosted-edge-input")
    elif options.hosted_interface_input:
        cmd.append("--hosted-interface-input")
        env = {key: value for key, value in env.items() if not key.upper().startswith("WEBVIEW2_")}
        env.update(TEMP=str(profile_root), TMP=str(profile_root))
        seconds = min(seconds, HOSTED_INTERFACE[case][0])
    else:
        env["ASTRA_DIAGNOSTIC_DESKTOP"] = desktop
    with Job(Windows(), cmd, env, desktop=desktop) as job:
        wait = job.api.wait_handle(job.process.process, int(1000 * seconds))
        if wait == 258:
            return "deadline"
        if wait != 0:
            raise ctypes.WinError(ctypes.get_last_error())
        kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        kernel.GetExitCodeProcess.argtypes = [wt.HANDLE, ctypes.POINTER(wt.DWORD)]
        result = wt.DWORD()
        if not kernel.GetExitCodeProcess(job.process.process, ctypes.byref(result)):
            raise ctypes.WinError(ctypes.get_last_error())
        return result.value


def hosted_interface_case(options, case, digest):
    from site_efficiency import runner

    profile_root = runner.disposable_profile()
    try:
        code = execute(None, options, case, profile_root)
    finally:
        removed = runner.remove_profile(profile_root)
    path = options.out / case / HOSTED_INTERFACE[case][1]
    if not path.is_file():
        message = "Exceeded the live check deadline" if code == "deadline" else "No structured report was produced"
        return {"exit": code or 1, "error": message, "profile_removed": removed}
    try:
        result = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return {"exit": code or 1, "error": "The live check report could not be read", "profile_removed": removed}
    errors = [result.get("error") or result.get("failure")]
    checks = result.get("checks", {})
    if isinstance(checks, dict):
        errors.extend(f"{name}: {check.get('detail', 'failed')}" for name, check in checks.items()
                      if check.get("status") == "failed")
    if result.get("sha256") != digest or result.get("desktop") != "hosted_input":
        errors.append("The report did not verify the candidate and hosted desktop")
    if not removed or result.get("profile_removed") is False:
        errors.append("The disposable profile could not be removed")
    status = result.get("status", "missing")
    if status != "passed" and not any(errors):
        errors.append(f"Complete live evidence was unavailable ({status})")
    entry = {"exit": code or int(any(errors)), "status": status, "profile_removed": removed}
    details = [re.sub(r"https?://[^\s'\"]+", "[fixture URL]", str(error)) for error in errors if error]
    if details:
        entry["errors"] = [" ".join(detail.split())[:350] for detail in details[:8]]
    if "fixture" in result:
        entry["fixture"] = result["fixture"]
    return entry


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--seconds", type=float, default=32, help="per-check time limit")
    parser.add_argument("--child", action="store_true", help=argparse.SUPPRESS)
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--hosted-edge-input", action="store_true",
                       help="Use the input desktop of the dedicated hosted Edge VM")
    modes.add_argument("--hosted-interface-input", action="store_true",
                       help="Use the input desktop of the exact-candidate interface workflow")
    parser.add_argument("cases", choices=(*CHECKS, *SUITES), nargs="+")
    options = parser.parse_args()
    if options.child and (len(options.cases) != 1 or options.cases[0] not in CHECKS):
        parser.error("A child must run one individual check")
    options.cases = [case for name in options.cases for case in SUITES.get(name, (name,))]
    options.exe, options.out = options.exe.resolve(), options.out.resolve()
    if (os.name != "nt" or not options.exe.is_file() or options.exe.name.lower() != "astra.exe"
            or not 1 <= options.seconds <= 90 or len(set(options.cases)) != len(options.cases)):
        parser.error("Use Windows, an Astra executable, 1–90 seconds and unique checks")
    if options.hosted_edge_input and options.cases != ["roundtrip_edge"]:
        parser.error("The hosted Edge input job runs only the Edge round trip")
    if options.hosted_interface_input and set(options.cases) - HOSTED_INTERFACE.keys():
        parser.error("The hosted interface job accepts only titlebar, tabs, sidebar, context and travel-history probes")
    if options.child:
        return child(options, options.cases[0])
    if options.hosted_edge_input:
        from roundtrip_edge import require_hosted_input_desktop

        require_hosted_input_desktop()
    options.out.mkdir(parents=True, exist_ok=False)
    with options.exe.open("rb") as src:
        report = {"sha256": hashlib.file_digest(src, "sha256").hexdigest(), "cases": {}}
    display = nullcontext()
    if options.hosted_interface_input:
        from hosted_gestures import gesture_display

        display = gesture_display(options.exe, report["sha256"])
    with display:
        for case in options.cases:
            start = time.monotonic()
            if options.hosted_interface_input:
                entry = hosted_interface_case(options, case, report["sha256"])
            elif options.hosted_edge_input:
                entry = {"exit": execute(None, options, case)}
            else:
                entry = {"exit": run_on_desktop(lambda desktop: execute(desktop, options, case))}
            entry["elapsed_seconds"] = round(time.monotonic() - start, 2)
            print(case, entry, flush=True)
            report["cases"][case] = entry
            (options.out / "summary.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    return int(any(row["exit"] != 0 for row in report["cases"].values()))


if __name__ == "__main__":
    sys.exit(main())
