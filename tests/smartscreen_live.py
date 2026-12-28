"""Read Astra's SmartScreen requirement using real WebView2 controllers.

Run with tests/isolated_checks.py on a disposable desktop. The default case
uses loopback fixtures and reads the native Site information dialog. The
separate opt-in case also observes two benign Microsoft URL reputation demos.
Both cases use normal Windows policy.
"""

import argparse
from contextlib import contextmanager
import ctypes
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import time

from features import LB_SETCURSEL, WM_COMMAND
from isolated_checks import check_desktop
from msaa_live import ROLE_PUSH_BUTTON, client_for, require
from origin_live import IDCANCEL, OriginRun
from private import ProfileBrowser
from smoke import SmokeFailure, VK_CONTROL, loopback_fixture
from websites import accessibility


SITE = "Site information"
REPORT = "Phishing and malware protection"
REPORT_ROW = f"{REPORT} · SmartScreen"
HTTP_CUE = "HTTP is unencrypted. Avoid entering passwords or payment details."
REQUIRED = "This tab requires SmartScreen reputation checks."
OVERRIDE = "Windows can override this setting."
VERDICT = "Astra cannot confirm whether SmartScreen checked this page or whether it is safe."
DISCLOSURE = "It sends information about sites and downloads it checks to Microsoft."
NAVIGATION_TITLE = "Astra SmartScreen navigation fixture"
SITE_CHANGED = "The site changed. Open Site information again."
VENDOR_DEMOS = {
    "phishing": ("https://nav.smartscreen.msft.net/phishingdemo.html", "phishing threats"),
    "malware": ("https://nav.smartscreen.msft.net/other/malware.html", "harmful programs"),
}


class NavigationHandler(BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path == "/":
            body = f"""<!doctype html><title>{NAVIGATION_TITLE}</title><link rel="icon" href="data:,">
<script>
fetch('/destination', {{cache: 'no-store', credentials: 'omit'}}).then(async response => {{
    if (response.ok) location.assign(await response.text());
}});
</script>""".encode("utf-8")
            content_type = "text/html; charset=utf-8"
        elif self.path == "/destination":
            self.server.requested_destination.set()
            if not self.server.release_destination.wait(12):
                return self.send_error(408)
            body = self.server.destination.encode("ascii")
            content_type = "text/plain; charset=utf-8"
        else:
            return self.send_error(404)
        self.send_response(200)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, _format, *_args):
        pass


@contextmanager
def navigation_fixture(destination):
    # Only the test controls when the rendered source page may navigate.
    with ThreadingHTTPServer(("127.0.0.1", 0), NavigationHandler) as server:
        server.destination = destination
        server.requested_destination = threading.Event()
        server.release_destination = threading.Event()
        worker = threading.Thread(target=server.serve_forever, args=(0.05,), daemon=True)
        worker.start()
        try:
            yield server
        finally:
            server.shutdown()
            worker.join()


class SmartScreenRun(OriginRun):
    def open_site_picker(self, origin):
        cue = [HTTP_CUE, origin]

        def invoke_indicator():
            with client_for(self, self.frame) as client:
                matches = [
                    child for child in client.children()
                    if client.integer(13, "accRole", child) == ROLE_PUSH_BUTTON
                    and client.name(child) == SITE
                    and client.string(12, "accDescription", child).splitlines() == cue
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

        lines = self.read_report(picker, origin, loaded)
        return {"dialog_text": lines, "menu_cancel_checked": cancel_first}

    def read_report(self, picker, origin, loaded):
        require(self.select_row(picker, REPORT_ROW) == REPORT_ROW, "Unexpected SmartScreen action label")
        dialog = self.dialog(REPORT)
        lines = self.detail(dialog).splitlines()
        require(lines and lines[0] == origin, "The SmartScreen report names the wrong origin")
        message = " ".join(" ".join(lines[1:]).split())
        for text in (REQUIRED, OVERRIDE, VERDICT, "Microsoft Defender SmartScreen", DISCLOSURE):
            require(text in message, f"The SmartScreen report omitted {text!r}. Dialog text was {message!r}")
        self.close_dialog(dialog)
        require(self.browser.state(self.frame) == loaded, "Reading the SmartScreen report changed the page")
        return lines

    def stale_picker(self, target):
        destination = target.url("three")
        before = target.beacons("three")
        with navigation_fixture(destination) as source:
            origin = f"http://127.0.0.1:{source.server_port}"
            source_url = f"{origin}/"
            self.browser.navigate(self.frame, source_url)
            self.wait("the source page to wait for navigation", lambda:
                      source.requested_destination.is_set() and self.browser.state(self.frame)
                      == (f"{NAVIGATION_TITLE} — Astra", source_url))
            picker = self.open_site_picker(origin)
            source.release_destination.set()
            self.wait("the destination document to render", lambda: target.beacons("three") > before)
            require(picker in self.windows(), "The source picker closed before the stale action could be selected")
            require(self.select_row(picker, REPORT_ROW) == REPORT_ROW, "Unexpected SmartScreen action label")
            self.wait("the stale picker to close", lambda: picker not in self.windows())
            changed = self.dialog(SITE)
            require(self.detail(changed).strip() == SITE_CHANGED, "The stale SmartScreen action was not rejected")
            require(not any(self.title(hwnd) == REPORT for hwnd in self.windows()),
                    "The stale picker opened a SmartScreen report")
            self.close_dialog(changed)

        loaded = ("Astra Fixture Three — Astra", destination)
        self.wait("the destination page to become active", lambda: self.browser.state(self.frame) == loaded)
        target_origin = f"http://127.0.0.1:{target.server_port}"
        lines = self.read_report(self.open_site_picker(target_origin), target_origin, loaded)
        return {"source_origin": origin, "destination_report": lines, "stale_action_message": SITE_CHANGED}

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
                checks["cross_origin_while_picker_open"] = self.stale_picker(second)
        finally:
            try:
                self.dismiss_dialogs()
            finally:
                self.browser.cleanup()
        require(self.browser.process.returncode == 0, "Astra did not close cleanly")

    def observe_demo(self, name, url, reason):
        # Start each allowlisted Microsoft demo in a fresh controller and
        # observe the document without activating any page controls.
        self.profile.mkdir()
        self.browser = ProfileBrowser(self.native, self.args.exe, self.profile, "Default", False, None)
        try:
            self.frame = self.wait("Astra main frame", self.first_frame)
            self.wait("a fresh browser window", lambda:
                      self.browser.state(self.frame) == ("New tab — Astra", ""))
            self.browser.navigate(self.frame, url)
            observation = self.wait_for_demo(name, url, reason)
        finally:
            self.browser.cleanup()
        require(self.browser.process.returncode == 0, "Astra did not close the demo cleanly")
        return {"url": url, **observation}

    def wait_for_demo(self, name, url, reason):
        deadline = time.monotonic() + 12
        observation = {"observation": "warning_not_observed"}
        while time.monotonic() < deadline:
            self.browser.ensure_running()
            state = self.browser.state(self.frame)
            if state and state[1] == url:
                view = accessibility(self.frame, self.browser.process.pid, timeout=2)
                if self.browser.state(self.frame) == state:
                    result = classify_demo(name, reason, state[0], view)
                    if result and result["observation"] == "warning_observed":
                        return result
                    if result:
                        observation = result
            time.sleep(0.2)
        return observation


def classify_demo(name, reason, caption, view):
    titles = view.get("titles", [])
    if len(titles) != 1:
        return None
    title = titles[0].casefold()
    nodes = view["nodes"]
    names = {node["name"].casefold() for node in nodes}
    if title == f"demonstration {name} website" and f"this is a demonstration {name} website" in names:
        return {"observation": "demo_content_observed", "document_title": titles[0]}

    captions_match = (caption.casefold().startswith("reported unsafe site")
                      and title.startswith("reported unsafe site"))
    heading = bool(names & {"this site has been reported as unsafe", "this website has been reported as unsafe"})
    safe_labels = {"close page", "go back", "back to safety"}
    safe_action = next((node["name"] for node in nodes
                        if node["type"] == "ControlType.Button" and node["name"].casefold() in safe_labels), None)
    branding = "microsoft defender smartscreen" in names
    if captions_match and heading and safe_action and branding and any(reason in text for text in names):
        return {"observation": "warning_observed", "document_title": titles[0],
                "safe_action": safe_action, "warning_reason": reason}
    return None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--vendor-url-demos", action="store_true",
                        help="visit two benign Microsoft SmartScreen URL reputation demos")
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
            if args.vendor_url_demos:
                checks["cloud_verdict"] = "not_attested"
                demos = checks["vendor_url_demos"] = {}
                for name, (url, reason) in VENDOR_DEMOS.items():
                    run = SmartScreenRun(args, first, Path(root) / f"vendor-{name}")
                    demos[name] = run.observe_demo(name, url, reason)
                if any(
                    result["observation"] != "warning_observed" for result in demos.values()
                ):
                    report["status"] = "unverified"
    except (OSError, SmokeFailure, subprocess.SubprocessError, Unsupported) as error:
        report.update(status="failed", failure=str(error))
    rendered = json.dumps(report, indent=2)
    (args.out / "results.json").write_text(rendered + "\n", encoding="utf-8")
    print(rendered, flush=True)
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
