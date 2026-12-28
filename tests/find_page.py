"""Verify Astra's native Find overlay searches and steps through a loopback page."""

import argparse
from contextlib import contextmanager
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import secrets
import subprocess
import sys
from threading import Lock, Thread
import time
from unittest.mock import patch

from features import ChildProcess, FeatureRun, GW_OWNER, powershell
from ram_delta import runner
from smoke import Browser, SmokeFailure, VK_CONTROL, VK_RETURN


WM_CHAR = 0x0102


class FixtureHandler(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_GET(self):
        if self.path != "/find-test":
            self.send_error(404)
            return
        body = f"""<!doctype html><meta charset="utf-8">
<title>Astra Fixture One</title><link rel="icon" href="data:,">
<style>
body {{ margin: 24px; min-height: 6100px; font: 24px system-ui; }}
.match {{ position: absolute; left: 24px; }}
</style>
<h1>Find test</h1>
<span class="match" style="top: 1500px">{self.server.term}</span>
<span class="match" style="top: 3500px">{self.server.term}</span>
<span class="match" style="top: 5500px">{self.server.term}</span>
<script>
let seq = 0;
const matches = [...document.querySelectorAll('.match')];
function report(event) {{
    const visible = matches.flatMap((element, index) => {{
        const rect = element.getBoundingClientRect();
        return rect.top >= 0 && rect.bottom <= innerHeight ? [index + 1] : [];
    }});
    navigator.sendBeacon('/position', JSON.stringify({{
        event, seq: ++seq, y: Math.round(scrollY), visible
    }}));
}}
addEventListener('load', () => report('load'), {{once: true}});
addEventListener('scroll', () => report('scroll'), {{passive: true}});
</script>""".encode("utf-8")
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        length = self.headers.get("Content-Length", "")
        if (
            self.path != "/position"
            or self.headers.get("Origin") != self.server.origin
            or not length.isdecimal()
            or not 0 < int(length) <= 512
        ):
            self.send_error(400)
            return
        try:
            sample = json.loads(self.rfile.read(int(length)))
        except ValueError:
            self.send_error(400)
            return
        with self.server.lock:
            self.server.samples.append(sample)
        self.send_response(204)
        self.end_headers()


class Fixture(ThreadingHTTPServer):
    def __init__(self):
        super().__init__(("127.0.0.1", 0), FixtureHandler)
        self.origin = f"http://127.0.0.1:{self.server_port}"
        self.term = "astrafind" + secrets.token_hex(6)
        self.lock = Lock()
        self.samples = []

    def url(self, _):
        return self.origin + "/find-test"

    def beacons(self, _):
        return len(self.snapshot())

    def snapshot(self):
        with self.lock:
            return sorted(self.samples, key=lambda row: row["seq"])


@contextmanager
def fixture_server():
    with Fixture() as server:
        thread = Thread(target=server.serve_forever, args=(0.05,), daemon=True)
        thread.start()
        try:
            yield server
        finally:
            server.shutdown()
            thread.join()


def find_field(popup, action=""):
    if action not in ("", "Next", "Previous"):
        raise ValueError("Invalid direction")
    return json.loads(
        powershell(rf"""
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$root = [System.Windows.Automation.AutomationElement]::FromHandle([IntPtr]{popup})
$walker = [System.Windows.Automation.TreeWalker]::ControlViewWalker
$pending = [Collections.Generic.Queue[object]]::new()
$pending.Enqueue($root)
$names = @()
for ($i = 0; $pending.Count -and $i -lt 250; $i++) {{
    $next = $pending.Dequeue()
    $current = $next.Current
    if ($current.ControlType -eq [System.Windows.Automation.ControlType]::Button) {{
        $names += $current.Name
        if ('{action}' -and $current.Name -match '\b{action}\b') {{
            $next.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke()
            ConvertTo-Json -Compress -InputObject @{{ name=$current.Name }}
            exit
        }}
    }}
    if (-not '{action}' -and $current.ControlType -eq [System.Windows.Automation.ControlType]::Edit -and
        $current.Name -eq 'Find on page') {{
        $pattern = $next.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern)
        ConvertTo-Json -Compress -InputObject @{{
            name=$current.Name; value=$pattern.Current.Value; focused=$current.HasKeyboardFocus
        }}
        exit
    }}
    $child = $walker.GetFirstChild($next)
    while ($child -and $pending.Count -lt 250) {{
        $pending.Enqueue($child)
        $child = $walker.GetNextSibling($child)
    }}
}}
throw "The owned Find popup did not expose the requested control. Buttons: $names"
""")
    )


def verify(suite, profile, fixture, evidence):
    def wait_for_position(label, event, visible, after=0):
        sample = suite.wait(
            label,
            lambda: next(
                (
                    row
                    for row in fixture.snapshot()
                    if row["event"] == event
                    and row["visible"] == visible
                    and row["seq"] > after
                ),
                None,
            ),
        )
        evidence[label] = sample
        return sample

    initial = wait_for_position("Initial viewport", "load", [])
    if initial["y"] != 0:
        raise SmokeFailure(f"The fixture started at Y={initial['y']} instead of 0")

    pid = suite.wait(
        "WebView2 child for the disposable profile",
        lambda: suite.webview_child(profile),
    )
    webview = object.__new__(Browser)
    webview.native = suite.native
    webview.process = ChildProcess(pid)
    try:

        def related_popups():
            return {
                hwnd
                for hwnd in suite.windows(webview)
                if suite.get_window(hwnd, GW_OWNER) == suite.frame
            }

        existing = related_popups()
        suite.press(ord("F"), VK_CONTROL)
        popup = suite.wait(
            "owned WebView2 Find popup",
            lambda: next(iter(related_popups() - existing), None),
        )
        webview.require_owned(popup)
        evidence["initial search field"] = find_field(popup)
        # Chromium's Views widget dispatches WM_CHAR to its focused edit. These
        # messages go only to the owned popup and trigger normal text editing.
        for character in fixture.term:
            webview.post(popup, WM_CHAR, ord(character), 1)
        evidence["search field"] = find_field(popup)
        if evidence["search field"]["value"] != fixture.term:
            raise SmokeFailure(
                "The owned Find edit did not accept the posted characters"
            )

        # Live search typically scrolls during typing. Submit if that runtime
        # waits for an explicit Enter, without stepping over a live result.
        deadline = time.monotonic() + 0.75
        while time.monotonic() < deadline and len(fixture.snapshot()) == 1:
            time.sleep(0.025)
        if len(fixture.snapshot()) == 1:
            webview.key(popup, VK_RETURN)

        first = wait_for_position("First match", "scroll", [1], initial["seq"])
        evidence["Next control"] = find_field(popup, "Next")
        second = wait_for_position("Next match", "scroll", [2], first["seq"])
        evidence["Previous control"] = find_field(popup, "Previous")
        previous = wait_for_position("Previous match", "scroll", [1], second["seq"])
        if not 0 < first["y"] < second["y"] or not 0 < previous["y"] < second["y"]:
            raise SmokeFailure("The Find actions did not scroll forward and back")
    finally:
        webview.process.close(webview.process.handle)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=Path("out/find-page"))
    parser.add_argument("--timeout", type=float, default=5)
    args = parser.parse_args()
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    if sys.platform != "win32" or not args.exe.is_file():
        parser.error("Provide an existing Windows Astra executable")
    if not 0 < args.timeout < float("inf"):
        parser.error("--timeout must be finite and positive")
    args.out.mkdir(parents=True, exist_ok=True)

    started = time.monotonic()
    report = {"status": "failed", "exe": str(args.exe), "evidence": {}}
    try:
        with args.exe.open("rb") as stream:
            report["sha256"] = hashlib.file_digest(stream, "sha256").hexdigest()
        directory = runner.disposable_profile()
        try:
            with fixture_server() as fixture:
                env = {
                    key: value
                    for key, value in os.environ.items()
                    if not key.upper().startswith("WEBVIEW2_")
                }
                env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = (
                    f"--disable-background-networking --proxy-server={fixture.origin}"
                )
                try:
                    with patch.dict(os.environ, env, clear=True):
                        suite = FeatureRun(args, fixture, directory)
                        with suite.session("find") as (_, profile):
                            verify(suite, profile, fixture, report["evidence"])
                finally:
                    report["positions"] = fixture.snapshot()
        finally:
            report["profile_removed"] = runner.remove_profile(directory)
        if not report["profile_removed"]:
            raise SmokeFailure(f"Could not remove the disposable profile {directory}")
        report["status"] = "passed"
    except (OSError, SmokeFailure, subprocess.SubprocessError, ValueError) as error:
        report["error"] = str(error)
        if getattr(error, "stderr", None):
            report["stderr"] = error.stderr
        print(f"FAIL  {error}", file=sys.stderr)
    finally:
        report["seconds"] = round(time.monotonic() - started, 3)
        (args.out / "results.json").write_text(
            json.dumps(report, indent=2) + "\n", encoding="utf-8"
        )
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
