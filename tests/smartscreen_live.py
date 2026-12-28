"""Read Astra's SmartScreen requirement using real WebView2 controllers.

Run with tests/isolated_checks.py on a disposable desktop. The browser only
navigates to loopback fixtures. Its SmartScreen setting is read through the
native Site information dialog with normal Windows policy in effect.
"""

import argparse
import ctypes
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from features import LB_SETCURSEL, WM_COMMAND
from isolated_checks import check_desktop
from msaa_live import ROLE_PUSH_BUTTON, client_for, require
from origin_live import IDCANCEL, OriginRun
from private import ProfileBrowser
from smoke import SmokeFailure, VK_CONTROL, loopback_fixture


SITE = "Site information"
REPORT = "Phishing and malware protection"
REPORT_ROW = f"{REPORT} · SmartScreen"
HTTP_CUE = "HTTP is unencrypted. Avoid entering passwords or payment details."
REQUIRED = "This tab requires SmartScreen reputation checks."
OVERRIDE = "Windows can override this setting."
VERDICT = "Astra cannot confirm whether SmartScreen checked this page or whether it is safe."
DISCLOSURE = "It sends information about sites and downloads it checks to Microsoft."


class SmartScreenRun(OriginRun):
    def open_site_picker(self, origin):
        cue = [HTTP_CUE, origin]

        def invoke_indicator():
            with client_for(self, self.frame) as client:
                matches = [
                    child for child in client.children()
                    if client.integer(13, "accRole", child) == ROLE_PUSH_BUTTON
                    and client.name(child).splitlines() == cue
                ]
                if not matches:
                    return False
                require(len(matches) == 1, f"Expected one native HTTP indicator for {origin}")
                client.invoke(matches[0])
                return True

        self.wait(f"the native HTTP indicator for {origin}", invoke_indicator)
        return self.dialog(SITE)

    def report_on(self, server, page, suffix, *, cancel_first=False):
        url = server.url(page)
        origin = f"http://127.0.0.1:{server.server_port}"
        loaded = (f"Astra Fixture {page.title()} — Astra{suffix}", url)
        before = server.beacons(page)
        self.browser.navigate(self.frame, url)
        self.wait(f"the {page} loopback document to render", lambda:
                  server.beacons(page) > before and self.browser.state(self.frame) == loaded)

        picker = self.open_site_picker(origin)
        if cancel_first:
            # Highlight the SmartScreen row before canceling, so accidental
            # activation of the highlighted action would open the report.
            control, rows = self.list_rows(picker)
            require(rows.count(REPORT_ROW) == 1, "The SmartScreen row is missing or duplicated")
            index = rows.index(REPORT_ROW)
            require(self.scalar(control, LB_SETCURSEL, index) == index,
                    "The SmartScreen row could not be highlighted")
            self.browser.post(picker, WM_COMMAND, IDCANCEL)
            self.wait("Site information to cancel", lambda: picker not in self.windows())
            require(not any(self.title(hwnd) == REPORT for hwnd in self.windows()),
                    "Cancel activated the SmartScreen report")
            require(self.browser.state(self.frame) == loaded, "Cancel changed the active document")
            picker = self.open_site_picker(origin)

        require(self.select_row(picker, REPORT_ROW) == REPORT_ROW, "Unexpected SmartScreen action label")
        dialog = self.dialog(REPORT)
        lines = self.detail(dialog).splitlines()
        require(lines and lines[0] == origin, "The SmartScreen report names the wrong origin")
        message = " ".join(" ".join(lines[1:]).split())
        for text in (REQUIRED, OVERRIDE, VERDICT, "Microsoft Defender SmartScreen", DISCLOSURE):
            require(text in message, f"The SmartScreen report omitted {text!r}. Dialog text was {message!r}")
        self.close_dialog(dialog)
        require(self.browser.state(self.frame) == loaded, "Reading the SmartScreen report changed the page")
        return {"dialog_text": lines, "menu_cancel_checked": cancel_first}

    def run(self, second, *, private, checks):
        suffix = " Private" if private else ""
        self.profile.mkdir()
        self.browser = ProfileBrowser(self.native, self.args.exe, self.profile, "Default", private, None)
        try:
            self.frame = self.wait("Astra main frame", self.first_frame)
            self.wait("a fresh browser window in the expected mode", lambda:
                      self.browser.state(self.frame) == (f"New tab — Astra{suffix}", ""))
            checks["first_tab"] = self.report_on(self.fixture, "one", suffix, cancel_first=True)
            if not private:
                self.press(ord("T"), VK_CONTROL)
                self.wait("a fresh second tab", lambda:
                          self.browser.state(self.frame) == ("New tab — Astra", ""))
                checks["second_tab"] = self.report_on(second, "two", suffix)
        finally:
            try:
                self.dismiss_dialogs()
            finally:
                self.browser.cleanup()
        require(self.browser.process.returncode == 0, "Astra did not close cleanly")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    if (sys.platform != "win32" or ctypes.sizeof(ctypes.c_void_p) != 8 or not args.exe.is_file()
            or args.exe.name.lower() != "astra.exe"):
        parser.error("Provide an Astra executable and use 64-bit Python on Windows")
    check_desktop()
    args.timeout = 6
    args.out.mkdir(parents=True, exist_ok=True)

    sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "benchmarks"))
    from runner import Browser as BenchmarkBrowser, Unsupported, verify_profile_policy

    checks = {"regular": {}, "private": {}, "cloud_verdict": "not_exercised",
              "setting_readback_failure": "not_exercised"}
    with args.exe.open("rb") as source:
        report = {"sha256": hashlib.file_digest(source, "sha256").hexdigest(), "checks": {"ASTRA-0617": checks}}
    try:
        verify_profile_policy(BenchmarkBrowser("Astra", args.exe, ""))
        with (
            tempfile.TemporaryDirectory(prefix="astra-smartscreen-", ignore_cleanup_errors=True) as root,
            loopback_fixture() as first,
            loopback_fixture() as second,
        ):
            SmartScreenRun(args, first, Path(root) / "regular").run(second, private=False, checks=checks["regular"])
            SmartScreenRun(args, first, Path(root) / "private").run(second, private=True, checks=checks["private"])
        report["status"] = "passed"
    except (OSError, SmokeFailure, subprocess.SubprocessError, Unsupported) as error:
        report.update(status="failed", failure=str(error))
    rendered = json.dumps(report, indent=2)
    (args.out / "results.json").write_text(rendered + "\n", encoding="utf-8")
    print(rendered, flush=True)
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
