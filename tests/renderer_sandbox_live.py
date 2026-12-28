"""Verify renderer and helper isolation observations in Astra Task Manager.

    python -B tests/renderer_sandbox_live.py --exe target/release/astra.exe
"""

import argparse
import ctypes
import hashlib
import json
import os
from pathlib import Path
import re
import tempfile
from unittest.mock import patch

import lifecycle
import quick_sleep
import smoke
from site_isolation import ProcessInspection
from tab_memory import cells


ARGUMENTS = "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"


def launch_environment(arguments):
    environment = {
        name: value
        for name, value in os.environ.items()
        if not name.upper().startswith("WEBVIEW2_")
    }
    environment[ARGUMENTS] = arguments
    return patch.dict(os.environ, environment, clear=True)


class RendererSandbox(ProcessInspection):
    def check_launch_guard(self, profile, url, report):
        output = self.args.out / "startup"
        output.mkdir(exist_ok=True)
        unreviewed = "--astra-unreviewed-switch"
        with launch_environment(unreviewed):
            self.browser = smoke.Browser(
                self.native, self.args.exe, profile, output, False, launch_args=(url,),
            )
        try:
            dialog = self.wait("the inherited switch rejection", lambda: self.dialog("Astra Browser"))
            field = self.browser.address(dialog)
            lifecycle.require(field is not None, "Missing startup error description")
            body = ctypes.create_unicode_buffer(2048)
            self.browser.send(field, smoke.WM_GETTEXT, len(body), body)
            lifecycle.require(
                "Astra blocked inherited browser switches." in body.value
                and f"Clear {ARGUMENTS}" in body.value
                and unreviewed not in body.value,
                f"Expected a startup rejection without argument disclosure: {body.value!r}",
            )
            engine_profile = profile / "profiles" / "Default" / "WebView2"
            lifecycle.require(
                engine_profile.is_dir() and not any(engine_profile.iterdir()),
                "WebView2 initialized data before the launch guard rejected the switch",
            )
            with self.server.lock:
                lifecycle.require(not self.server.ready.get("front"), "The blocked fixture loaded")
            report["unreviewed_switch_blocked_before_runtime"] = True
            self.passed("Astra blocked an unreviewed switch before WebView2 startup")
            self.browser.post(dialog, smoke.WM_CLOSE)
            self.browser.process.wait(timeout=5)
        finally:
            self.browser.cleanup()

    def run(self, reader, report, guard_profile):
        self.report = report
        origin = f"http://127.0.0.1:{self.server.server_port}"
        url = f"{origin}/front"
        self.check_launch_guard(guard_profile, url, report)
        with launch_environment(f"--enable-features=HardwareMediaKeyHandling --proxy-server={origin}"):
            self.launch()
        self.browser.navigate(self.frame, url)
        self.wait("the loopback fixture", lambda: self.at("front"))
        report["reviewed_media_key_and_loopback_options_started"] = True
        self.passed("Astra loaded the fixture with the reviewed media key and loopback proxy options")
        manager = self.open_manager()
        try:
            def mapped_pid():
                rows = reader.read(manager, self.browser.process.pid)
                if len(rows) != 1 or rows[0]["name"] != "Lifecycle front":
                    return None
                fields = cells(rows[0])
                lifecycle.require(fields.get("Address") == url, "Wrong fixture tab")
                value = fields.get("Renderer PID(s)", "")
                if re.fullmatch(r"[1-9][0-9]*", value):
                    return int(value)
                return None

            pid = self.wait("the fixture's renderer PID", mapped_pid)
            details = self.renderer_details(manager, pid)
            lifecycle.require(mapped_pid() == pid, "Renderer mapping changed during inspection")
            report.update(renderer_pid=pid, details=details)
            check_restrictions(details)
            self.passed("Task Manager reported enforced restrictions for the fixture renderer")
            signature, dynamic_code = check_mitigation_readbacks(details)
            lifecycle.require(
                signature[0] != "unavailable" and dynamic_code != "unavailable",
                "Both added mitigation policies must be readable for the fixture renderer",
            )
            self.passed("Task Manager read the fixture renderer's binary-signature and dynamic-code policies")

            helpers = report["webview_helpers"] = []
            for kind, labels in [("GPU", ("GPU",)), ("Utility", ("Utility", "Network service"))]:
                role, helper_pid, details = self.process_details(manager, labels)
                helpers.append({"role": role, "pid": helper_pid, "details": details})
                check_helper_observations(kind, details)
                self.passed(f"Task Manager read isolation settings for a WebView2 {role} process")
            lifecycle.require(
                len({pid, *(helper["pid"] for helper in helpers)}) == 3,
                "Expected distinct WebView2 process IDs",
            )

            _, broker_pid, broker_details = self.process_details(manager, ("Browser",))
            report["webview_broker_pid"] = broker_pid
            lifecycle.require(
                "Windows job membership " not in broker_details
                and " isolation observations" not in broker_details
                and "Binary signature policy" not in broker_details
                and "Dynamic-code blocking" not in broker_details,
                "The runtime browser broker received a sandbox inspection",
            )
            self.passed("The WebView2 browser broker remained outside the isolation inspector")
        finally:
            self.close_manager(manager)


def check_restrictions(details):
    lines = details.splitlines()
    token = next((line for line in lines if line.startswith("Renderer token · ")), "")
    token_flags = next((line for line in lines if line.startswith("Filtered ")), "")
    lifecycle.require(
        re.fullmatch(r"Renderer token · integrity (?:untrusted|low) · AppContainer .+", token),
        f"Expected an untrusted or low-integrity renderer, got {token!r}",
    )
    lifecycle.require(
        token.split(" · ")[-1].startswith("AppContainer yes")
        or "Restricted token yes" in token_flags.split(" · "),
        "Neither an AppContainer nor a restricted token was observed",
    )
    missing = {"Elevated no", "UIAccess no", "No-write-up on"} - set(token_flags.split(" · "))
    lifecycle.require(not missing, f"Missing renderer token restrictions: {sorted(missing)}")
    lifecycle.require(
        "Windows job membership yes (limits unknown)" in lines,
        "Windows job membership was not observed",
    )
    lifecycle.require(
        any(
            re.fullmatch(
                r"Win32k lockdown on · Child process restriction on(?: \(secure processes exempt\))?",
                line,
            )
            for line in lines
        ),
        "Win32k lockdown and ordinary child-process blocking were not both observed",
    )


def check_helper_observations(kind, details):
    lines = details.splitlines()
    observation_labels = (
        f"{kind} token · ",
        "Filtered ",
        "Windows job membership ",
        "Win32k lockdown ",
        "Control Flow Guard ",
        "Executable image blocking ",
        "Prefer System32 ",
    )
    lifecycle.require(
        f"{kind} isolation observations unavailable." not in lines
        and "Process isolation observations · WebView2 selects policies by process role" in lines,
        f"No {kind} isolation readback was available",
    )
    lifecycle.require(
        f"{kind} token unavailable" in lines
        or any(line.startswith(f"{kind} token · ") for line in lines),
        f"Missing {kind} token observation status",
    )
    lifecycle.require(
        "Renderer isolation check" not in details and "Review renderer isolation" not in details,
        f"Renderer requirements were applied to the {kind} process",
    )
    signature, dynamic_code = check_mitigation_readbacks(details)
    lifecycle.require(
        signature[0] != "unavailable"
        or dynamic_code != "unavailable"
        or any(
            line.startswith(observation_labels)
            and re.search(r"\b(?:on|off|yes|no|audit only|untrusted|low|medium|high|system)\b", line)
            for line in lines
        ),
        f"Only unavailable isolation settings were reported for {kind}",
    )


def check_mitigation_readbacks(details):
    def read_line(label, pattern):
        lines = [line for line in details.splitlines() if line.startswith(label)]
        lifecycle.require(len(lines) == 1, f"Expected one {label} observation")
        match = re.fullmatch(pattern, lines[0][len(label):])
        lifecycle.require(match is not None, f"Invalid {label} observation: {lines[0]!r}")
        return match.groups()

    status = r"(on|off|audit only|unavailable)"
    signature = read_line(
        "Binary signature policy · ",
        rf"Microsoft-only {status} · Store-only {status}",
    ) + read_line("Microsoft, Store or WHQL signatures only ", r"(on|off|unavailable)")
    lifecycle.require(
        signature.count("unavailable") in (0, len(signature)),
        "The three signature observations must share the same query availability",
    )
    (dynamic_code,) = read_line(
        "Dynamic-code blocking ",
        r"(on(?: \((?:thread opt-out|remote downgrade|thread opt-out and remote downgrade) "
        r"allowed\))?|off|audit only|unavailable)",
    )
    return signature, dynamic_code


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--out", type=Path, default=Path("out/renderer-sandbox"))
    args = parser.parse_args()
    args.timeout = 15
    args.exe = args.exe.resolve(strict=True)
    args.out.mkdir(parents=True, exist_ok=True)
    with args.exe.open("rb") as executable:
        digest = hashlib.file_digest(executable, "sha256").hexdigest()
    report = {"exe": str(args.exe), "sha256": digest, "status": "failed"}
    try:
        with (
            tempfile.TemporaryDirectory(prefix="astra-renderer-sandbox-", ignore_cleanup_errors=True) as root,
            lifecycle.fixtures() as server,
            quick_sleep.TaskRows() as reader,
        ):
            test = RendererSandbox(args, Path(root) / "profile", server)
            report["checks"] = test.checks
            try:
                test.run(reader, report, Path(root) / "startup-guard")
                test.close_fixtures()
                report["status"] = "passed"
            finally:
                if test.browser:
                    if hwnd := test.dialog("Process details"):
                        test.browser.post(hwnd, smoke.WM_CLOSE)
                    if hwnd := test.manager():
                        test.browser.post(hwnd, smoke.WM_CLOSE)
                    test.browser.cleanup()
    except Exception as error:
        report["error"] = str(error)
        raise
    finally:
        (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
