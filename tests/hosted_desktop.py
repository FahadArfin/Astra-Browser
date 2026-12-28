"""Short opt-in checks on a disposable GitHub-hosted Windows machine."""

import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import time

from hosted_clipboard import HOSTED_CLIPBOARD


PROBES = {
    "foreground": (
        ("notification", "permissions_live", ("--hosted-foreground",), 60),
        ("protocol", "permissions_live", ("--hosted-protocol",), 60),
        ("floating", "auto_float", (), 75),
    ),
    "clipboard": (
        ("address", "address_ops_live", ("--hosted-clipboard",), 55),
        ("link", "video_link_live", ("--clipboard", "--hosted-clipboard"), 55),
    ),
}


def matches_copy_clean(check):
    page = check["page_menu"]
    draft = check["draft_address_menu"]
    address = page["current_address"]
    if not isinstance(address, str):
        return False
    origin, route, current = address.partition("/smoke/")
    loopback = re.fullmatch(r"http://127\.0\.0\.1:([1-9][0-9]{0,4})", origin)
    return (route == "/smoke/"
            and loopback is not None and int(loopback[1]) <= 65535
            and current == "two?utm_source=fixture&keep=a%2Fb&fbclid=fixture&keep=2&flag#target"
            and page["clipboard_address"] == origin + "/smoke/two?keep=a%2Fb&keep=2&flag#target"
            and draft["draft"] == origin + "/smoke/one?utm_medium=fixture&keep=x%2Fy#draft"
            and draft["clipboard_address"] == origin + "/smoke/one?keep=x%2Fy#draft")


def matches_scope(name, report):
    if name == "notification":
        check = report["checks"]["ASTRA-0609"]
        notification = check["notification"]
        prompt = notification["native_prompt"]
        document = notification["fixture_document"]
        origin = re.fullmatch(r"http://127\.0\.0\.1:([1-9][0-9]{0,4})", notification["origin"])
        return (check["status"] == notification["status"] == "passed"
                and notification["mode"] == "hosted-foreground"
                and document["document_get"] > 0 and document["ready"] > 0
                and document["unsupported"] == document["insecure"] == 0
                and notification["initial_web_permission"] == "default"
                and notification["owner_foreground_before_activation"] is True
                and notification["trusted_activation"] is True
                and origin is not None and int(origin.group(1)) <= 65535
                and prompt["title"] == "Notification permission"
                and prompt["origin"] == notification["origin"]
                and prompt["button"] == "Block"
                and notification["web_outcome"] == notification["fresh_document_permission"] == "denied"
                and notification["saved_site_permission"] == "Block")
    if name == "protocol":
        check = report["checks"]["ASTRA-0618"]
        notice = check["native_notice"]
        return (check["status"] == "passed" and check["mode"] == "hosted-unregistered-protocol"
                and check["native_banner"] == "Astra navigation protection"
                and notice in ("Blocked external app launch", "Blocked unsafe navigation")
                and check["external_scheme_hook_observed"] is (notice == "Blocked external app launch")
                and all(check[key] is True for key in (
                    "protocol_was_unregistered", "native_banner_owned", "nonactivating",
                    "source_kept_foreground", "original_document_retained",
                    "original_renderer_retained", "trusted_activation",
                ))
                and type(check["extra_related_windows"]) is int and check["extra_related_windows"] == 0)
    if name == "floating":
        on = report["on"]
        return (report["evidence_scope"] == "foreground_auto_float"
                and on["windows"] == 2
                and on["source_kept_focus"] is True
                and on["mouse_activation_result"] == 3  # MA_NOACTIVATE
                and on["destination_preserved_after_dismissal"] is True
                and on["frame_after_dismissal_return"] >= on["frame_after_return"] + 3
                and report["off"]["windows"] == report["opt-out"]["windows"] == 1)
    if name == "address":
        checks = report["checks"]
        shortcut_search = checks["L217"]["shortcut_selected_provider_search"]
        shortcut_connects = shortcut_search["new_loopback_proxy_connects"]
        return (report["clipboard_scope"] == HOSTED_CLIPBOARD
                and report["isolated_clipboard"] is False
                and checks["L212"]["selected_provider"] == "Bing"
                and checks["L217"]["address_menu_search"]["new_loopback_proxy_connects"] > 0
                and checks["L217"]["new_ready_beacons"] > 0
                and shortcut_search["address"] == (
                    "https://www.bing.com/search?q=astra+caf%C3%A9+%26+%F0%9F%9A%80"
                )
                and type(shortcut_connects) is int and shortcut_connects > 0
                and matches_copy_clean(checks["L218"])
                and all(checks["L232"][operation]["station_clipboard_changed"] is True
                        for operation in ("copy_paste", "cut_paste")))
    if name == "link":
        port = report["fixture_port"]
        return (type(port) is int and 1 <= port <= 65535
                and report["clipboard_scope"] == HOSTED_CLIPBOARD
                and report["isolated_exact_clipboard"] is False
                and report["exact_clipboard"] is True
                and report["copied_video_url"] == "https://www.youtube.com/watch?v=8aGhZQkoFbQ"
                and report["copied_url"] == f"http://127.0.0.1:{port}/unvisited?q=%2F%20&flag&q=a+b&si=record-value#part"
                and all(report[f"{key}_clipboard_unchanged"] is True for key in ("signed", "sensitive")))
    return False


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
