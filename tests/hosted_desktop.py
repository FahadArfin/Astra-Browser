"""Short opt-in checks on a disposable GitHub-hosted Windows machine."""

from contextlib import nullcontext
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
        ("frame_motion", "frame_motion_live", ("--hosted-foreground",), 35),
        ("notification", "permissions_live", ("--hosted-foreground",), 95),
        ("protocol", "permissions_live", ("--hosted-protocol",), 60),
        ("floating", "auto_float", (), 75),
    ),
    "clipboard": (
        ("native-address-clipboard", "native_address_clipboard_live", (), 55),
        ("clean-address", "address_ops_live", ("--hosted-clipboard", "--copy-clean-only"), 55),
        ("paste-go", "paste_go_live", (), 65),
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


def matches_notification(decision, choice, expected):
    prompt = decision["native_prompt"]
    document = decision["fixture_document"]
    origin = re.fullmatch(r"http://127\.0\.0\.1:([1-9][0-9]{0,4})", decision["origin"])
    return (decision["status"] == "passed" and decision["mode"] == "hosted-foreground"
            and document["document_get"] == document["ready"] == 1
            and document["unsupported"] == document["insecure"] == 0
            and decision["initial_web_permission"] == "default"
            and decision["owner_foreground_before_activation"] is True
            and decision["trusted_activation"] is True
            and origin is not None and int(origin.group(1)) <= 65535
            and prompt == {"title": "Notification permission", "origin": decision["origin"], "button": choice}
            and decision["web_outcome"] == decision["fresh_document_permission"] == expected
            and decision["restarted_document_permission"] == expected
            and decision["saved_site_permission"] == choice)


def matches_scope(name, report):
    if name == "frame_motion":
        motion = report["motion"]
        if (report["scope"] != "hosted-foreground" or report["cursor_restored"] is not True
                or motion["status"] != "verified" or motion["mode"] != "animated"
                or motion["high_contrast"] is not False or motion["os_client_animation"] is not True):
            return False
        for control_name in ("menu_hover", "address_focus"):
            control = motion[control_name]
            if control["status"] != "verified" or control["capture_source"] != "foreground screen pixels":
                return False
            attempt = control["attempts"][control["verified_attempt"]]
            result = attempt["classifications"][control["verified_strip"]]
            if (result["repeatable"] is not True
                    or attempt["enter"]["active_before"] is not False
                    or attempt["enter"]["active_after"] is not True
                    or attempt["leave"]["active_before"] is not True
                    or attempt["leave"]["active_after"] is not False
                    or any(len(result[direction]["intermediate_samples"]) < 2 for direction in ("enter", "leave"))):
                return False
        return True
    if name == "native-address-clipboard":
        check = report["checks"]["L232"]
        expected_text = {
            "edit_copy": "\u03a9 \u6c34 \U0001f680",
            "edit_cut": "e\u0301 \u2603 \U0001f642",
            "menu_copy": "\u00df \u6c34 \U0001f9ea",
            "menu_cut": "\u03bb a\u0308 \U0001f4a7",
        }
        prefix, suffix = "\U0001f9ed [start]", "[end]"
        start = len(prefix.encode("utf-16-le")) // 2
        if report["clipboard_scope"] != HOSTED_CLIPBOARD or check["initial_address"] != "":
            return False
        for operation, text in expected_text.items():
            case = check[operation]
            end = start + len(text.encode("utf-16-le")) // 2
            copied = operation.endswith("_copy")
            if (case["clipboard_text"] != text
                    or case["address_after_copy_or_cut"] != prefix + (text if copied else "") + suffix
                    or case["selection_after_copy_or_cut_utf16"] != [start, end if copied else start]
                    or case["address_after_paste"] != prefix + text + suffix
                    or case["caret_after_paste_utf16"] != end
                    or case["clipboard_sequence_changed"] is not True
                    or case["paste_preserved_clipboard_sequence"] is not True):
                return False
        return True
    if name == "paste-go":
        from paste_go_live import matches_paste_go
        return matches_paste_go(report)
    if name == "clean-address":
        check = report["checks"]["L218"]
        return (report["clipboard_scope"] == HOSTED_CLIPBOARD
                and report["isolated_clipboard"] is False
                and matches_copy_clean(check)
                and check["page_menu"]["unsubmitted_draft"] == check["draft_address_menu"]["draft"]
                and check["draft_address_menu"]["selection_preserved"] is True
                and check["restored_tab_address"] == check["page_menu"]["current_address"]
                and check["unexpected_destination_requests"] == 0)
    if name == "notification":
        check = report["checks"]["ASTRA-0609"]
        notification = check["notification"]
        decisions = notification["decisions"]
        return (check["status"] == notification["status"] == "passed"
                and notification["mode"] == "hosted-foreground"
                and matches_notification(decisions["Block"], "Block", "denied")
                and matches_notification(decisions["Allow"], "Allow", "granted")
                and decisions["Block"]["origin"] != decisions["Allow"]["origin"])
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
        startup = checks["startup_fixture"]
        clean_copy = checks["L218"]
        current_address = clean_copy["page_menu"]["current_address"]
        shortcut_search = checks["L217"]["shortcut_selected_provider_search"]
        shortcut_connects = shortcut_search["new_loopback_proxy_connects"]
        return (report["clipboard_scope"] == HOSTED_CLIPBOARD
                and report["isolated_clipboard"] is False
                and report["desktop"] == "hosted-input"
                and matches_copy_clean(clean_copy)
                and startup["address"] == current_address.partition("/smoke/")[0] + "/smoke/one"
                and startup["frame_matches"] is True
                and all(type(startup[field]) is int and startup[field] > 0
                        for field in ("document_requests", "ready_beacons"))
                and checks["L212"]["selected_provider"] == "Bing"
                and checks["L217"]["address_menu_search"]["new_loopback_proxy_connects"] > 0
                and checks["L217"]["new_ready_beacons"] > 0
                and shortcut_search["address"] == (
                    "https://www.bing.com/search?q=astra+caf%C3%A9+%26+%F0%9F%9A%80"
                )
                and type(shortcut_connects) is int and shortcut_connects > 0
                and all(checks["L232"][operation]["station_clipboard_changed"] is True
                        for operation in ("copy_paste", "cut_paste")))
    if name == "link":
        port = report["fixture_port"]
        document = report["fixture_document"]
        return (type(port) is int and 1 <= port <= 65535
                and report["clipboard_scope"] == HOSTED_CLIPBOARD
                and report["desktop"] == "hosted-input"
                and report["isolated_exact_clipboard"] is False
                and report["exact_clipboard"] is True
                and document["get"] == document["ready"] == 1
                and document["trusted_contexts"] == {key: 1 for key in ("video", "ordinary", "signed", "sensitive")}
                and report["source_tab_preserved"] is True
                and report["destination_requests"] == {"loopback": 0, "youtube": 0}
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
        if name == "frame_motion" and os.environ.get("ASTRA_HOSTED_ENABLE_ANIMATION") != "true":
            print("Animation requires the opt-in display check.", flush=True)
            continue
        folder = output / name
        command = [sys.executable, "-B", f"tests/{script}.py", "--exe", str(exe), "--out", str(folder), *flags]
        start = time.monotonic()
        print(f"::group::{name}", flush=True)
        preferences = {}
        try:
            animation = nullcontext()
            if name == "frame_motion":
                from frame_motion_live import enabled_hosted_animation

                animation = enabled_hosted_animation(exe, preferences)
            with animation:
                run = subprocess.run(command, timeout=timeout, check=False)
                report = json.loads((folder / "results.json").read_text(encoding="utf-8"))
            if preferences:
                report["hosted_animation_preference"] = preferences
            ok = (run.returncode == 0 and report["status"] == "passed" and report["sha256"] == digest
                  and matches_scope(name, report))
            print(json.dumps(report, ensure_ascii=True), flush=True)
        except (OSError, RuntimeError, KeyError, TypeError, ValueError, IndexError, subprocess.TimeoutExpired) as error:
            if preferences:
                print(json.dumps({"frame_motion_hosted_animation_preference": preferences}), flush=True)
            print(f"{name} failed to produce complete evidence. {error}", flush=True)
            ok = False
        results[name] = bool(ok)
        print(f"{name} passed={ok} elapsed={time.monotonic() - start:.2f}s", flush=True)
        print("::endgroup::", flush=True)
        if preferences and preferences.get("restored") is not True:
            break
    print(json.dumps({"scope": scope, "sha256": digest, "passed": results}), flush=True)
    return 0 if all(results.values()) else 1


if __name__ == "__main__":
    sys.exit(main())
