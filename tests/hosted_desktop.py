"""Short opt-in checks on a disposable GitHub-hosted Windows machine."""

import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import time


PROBES = {
    "foreground": (
        ("notification", "permissions_live", ("--hosted-foreground",), 60),
        ("floating", "auto_float", (), 75),
    ),
    "clipboard": (
        ("address", "address_ops_live", (), 42),
        ("link", "video_link_live", ("--clipboard",), 42),
    ),
}


def matches_scope(name, report):
    if name == "notification":
        notification = report["checks"]["ASTRA-0609"]["notification"]
        return (notification["status"] == "passed"
                and notification["mode"] == "hosted-foreground"
                and notification["owner_foreground_before_activation"] is True
                and notification["native_prompt"]["button"] == "Block"
                and notification["web_outcome"] == "denied"
                and notification["saved_site_permission"] == "Block")
    if name == "floating":
        return (report["evidence_scope"] == "foreground_auto_float"
                and report["on"]["windows"] == 2
                and report["on"]["source_kept_focus"] is True
                and report["off"]["windows"] == report["opt-out"]["windows"] == 1)
    if name == "address":
        checks = report["checks"]
        return (report["isolated_clipboard"] is True
                and checks["L212"]["selected_provider"] == "Bing"
                and checks["L217"]["address_menu_search"]["new_loopback_proxy_connects"] > 0
                and checks["L217"]["new_ready_beacons"] > 0
                and all(checks["L218"][menu]["clipboard_address"]
                        for menu in ("page_menu", "draft_address_menu"))
                and all(checks["L232"][operation]["station_clipboard_changed"] is True
                        for operation in ("copy_paste", "cut_paste")))
    return (name == "link" and report["signed_clipboard_unchanged"] is True
            and bool(report["copied_video_url"]) and bool(report["copied_url"]))


def main():
    expected = {
        "GITHUB_ACTIONS": "true", "GITHUB_EVENT_NAME": "workflow_dispatch",
        "GITHUB_REF": "refs/heads/main", "RUNNER_ENVIRONMENT": "github-hosted",
        "RUNNER_OS": "Windows", "RUNNER_ARCH": "X64",
    }
    workflow_ref = f"{os.environ.get('GITHUB_REPOSITORY')}/.github/workflows/windows-desktop.yml@refs/heads/main"
    if (os.name != "nt" or any(os.environ.get(k) != v for k, v in expected.items())
            or os.environ.get("GITHUB_WORKFLOW_REF") != workflow_ref
            or not re.fullmatch(r"[0-9]+", os.environ.get("GITHUB_RUN_ID", ""))
            or any(key in os.environ for key in (
                "ASTRA_DIAGNOSTIC_DESKTOP", "ASTRA_ADDRESS_TEST_STATION", "ASTRA_ADDRESS_TEST_PROFILE",
            ))):
        raise SystemExit("This check requires a disposable GitHub-hosted Windows desktop.")
    scope = os.environ.get("ASTRA_DESKTOP_SCOPE")
    if scope not in PROBES:
        raise SystemExit("Select the foreground or private clipboard scope.")
    exe = Path("candidate/astra.exe").resolve(strict=True)
    with exe.open("rb") as binary:
        digest = hashlib.file_digest(binary, "sha256").hexdigest()
    if digest != os.environ.get("ASTRA_BUILD_SHA256"):
        raise SystemExit("The selected binary changed after download.")
    output = Path("out/desktop") / scope
    output.mkdir(parents=True, exist_ok=False)
    results = {}
    for name, script, flags, timeout in PROBES[scope]:
        folder = output / name
        command = [sys.executable, "-B", f"tests/{script}.py", "--exe", str(exe), "--out", str(folder), *flags]
        start = time.monotonic()
        print(f"::group::{name}", flush=True)
        try:
            run = subprocess.run(command, timeout=timeout, check=False)
            report = json.loads((folder / "results.json").read_text(encoding="utf-8"))
            ok = (run.returncode == 0 and report["status"] == "passed" and report["sha256"] == digest
                  and matches_scope(name, report))
            print(json.dumps(report, ensure_ascii=True), flush=True)
        except (OSError, KeyError, TypeError, ValueError, subprocess.TimeoutExpired) as error:
            print(f"{name} failed to produce complete evidence. {error}", flush=True)
            ok = False
        results[name] = bool(ok)
        print(f"{name} passed={ok} elapsed={time.monotonic() - start:.2f}s", flush=True)
        print("::endgroup::", flush=True)
    print(json.dumps({"scope": scope, "sha256": digest, "passed": results}), flush=True)
    return 0 if all(results.values()) else 1


if __name__ == "__main__":
    sys.exit(main())
