"""Verify renderer and helper isolation observations in Astra Task Manager.

    python -B tests/renderer_sandbox_live.py --exe target/release/astra.exe
"""

import argparse
import hashlib
import json
from pathlib import Path
import re
import tempfile

import lifecycle
import quick_sleep
import smoke
from site_isolation import ProcessInspection
from tab_memory import cells


class RendererSandbox(ProcessInspection):
    def run(self, reader, report):
        self.report = report
        self.launch()
        url = f"http://127.0.0.1:{self.server.server_port}/front"
        self.browser.navigate(self.frame, url)
        self.wait("the loopback fixture", lambda: self.at("front"))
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
                and " isolation observations" not in broker_details,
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
    lifecycle.require(
        any(
            line.startswith(observation_labels)
            and re.search(r"\b(?:on|off|yes|no|audit only|untrusted|low|medium|high|system)\b", line)
            for line in lines
        ),
        f"Only unavailable isolation settings were reported for {kind}",
    )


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
                test.run(reader, report)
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
