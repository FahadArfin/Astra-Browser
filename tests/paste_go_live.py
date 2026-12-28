"""Verify Paste and go on the disposable hosted Windows input desktop."""

import argparse
from collections import Counter
from ctypes import wintypes as w
import json
import os
from pathlib import Path
import re
import subprocess
import sys
from urllib.parse import urlsplit

from address_ops_live import (
    ADDRESS_CONTROL, MF_BYPOSITION, MF_UNAVAILABLE, PROFILE_ENV, STATION_ENV, WM_PASTE,
    AddressFixture, HostedAddressRun, HostedInput,
)
from hosted_clipboard import HOSTED_CLIPBOARD, require_hosted_candidate
from smoke import SmokeFailure, VK_CONTROL, VK_SHIFT, bind, loopback_fixture
from wizard import WM_CHAR, assert_equal, disposable_workspace


START = "/smoke/one?paste_go=start"
SHORTCUT = "/smoke/two?paste_go=shortcut&keep=a%2Fb#clipboard"
ADDRESS_MENU = "/smoke/three?paste_go=address-menu&keep=x%2Fy#clipboard"
DRAFT = "/smoke/four?paste_go=draft"
MENU_LABEL = "Paste and &go"


class PasteGoRun(HostedAddressRun):
    def document_ready(self, address, evidence):
        parts = urlsplit(address)
        request = parts.path + "?" + parts.query
        page = parts.path.rsplit("/", 1)[-1]
        title = f"Astra Fixture {page.title()} \u2014 Astra"
        actual_title, actual_address = self.browser.state(self.frame)
        with self.fixture.lock:
            evidence.update(document_get=self.fixture.gets[request], renderer_ready=self.fixture.ready[page],
                            draft_get=self.fixture.gets[DRAFT])
        evidence.update(expected_address=address, address_matches=actual_address == address,
                        title_matches=actual_title == title)
        return (evidence["document_get"] > 0 and evidence["renderer_ready"] > 0
                and evidence["draft_get"] == 0 and evidence["address_matches"] and evidence["title_matches"])

    def invoke_paste_go_menu(self, draft):
        with self.address_popup(draft, "draft") as popup:
            menu, labels = self.address_menu_items(popup)
            if labels.count(MENU_LABEL) != 1:
                raise SmokeFailure(f"Expected one native {MENU_LABEL!r} command")
            item_state = bind(self.isolated.user, "GetMenuState", w.UINT, w.HMENU, w.UINT, w.UINT)
            state = item_state(menu, labels.index(MENU_LABEL), MF_BYPOSITION)
            if state == 0xFFFFFFFF or state & MF_UNAVAILABLE:
                raise SmokeFailure("The native Paste and go command was unavailable")
            self.authorize_clipboard(reading=True)
            self.browser.post(popup, WM_CHAR, ord("g"), 1)
            self.wait("the native Paste and go menu to close", lambda: not self.popup_window())

    def exercise(self, route, draft, activate, evidence):
        address = self.origin + route
        self.focus_edit()
        self.copy_text(f"  {address}  ")
        self.edit_text("")
        self.clipboard_message(WM_PASTE)
        assert_equal(self.address_text(), f"  {address}  ", "Exact owned clipboard readback")
        evidence["clipboard_roundtrip"] = True
        self.edit_text(draft)
        assert_equal(self.address_text(), draft, "Unsubmitted address draft")
        self.document_ready(address, evidence)
        for counter in ("document_get", "renderer_ready", "draft_get"):
            assert_equal(evidence[counter], 0, f"{counter} before Paste and go")
        clipboard = self.clipboard_sequence()
        self.authorize_clipboard(reading=True)
        activate()
        self.wait("Paste and go to load the exact clipboard address",
                  lambda: self.document_ready(address, evidence))
        self.authorize_clipboard(reading=True)
        assert_equal(self.clipboard_sequence(), clipboard, "Clipboard after Paste and go")
        evidence["clipboard_preserved"] = True

    def run(self):
        self.origin = f"http://127.0.0.1:{self.fixture.server_port}"
        self.report["origin"] = self.origin
        start = self.origin + START
        draft = self.origin + DRAFT
        # Seed a real renderer through the startup path before driving address input.
        self.browser = self.start_hosted_browser(start)
        try:
            self.frame = self.wait("an owned Astra frame and address edit", self.first_frame)
            self.isolated.window_thread(self.browser, self.frame)
            self.edit = self.control(self.frame, ADDRESS_CONTROL)
            assert_equal(self.class_name(self.edit), "Edit", "Native address control class")
            initial = self.report["initial"] = {}
            self.wait("the startup loopback document", lambda: self.document_ready(start, initial))
            shortcut = self.report["shortcut"] = {}
            self.exercise(SHORTCUT, draft, lambda: self.press(ord("L"), VK_CONTROL, VK_SHIFT), shortcut)
            menu = self.report["address_menu"] = {}
            self.exercise(ADDRESS_MENU, draft, lambda: self.invoke_paste_go_menu(draft), menu)
            menu["command"] = MENU_LABEL
        finally:
            try:
                self.dismiss_dialogs()
            finally:
                self.browser.cleanup()


def matches_paste_go(report):
    if (report["clipboard_scope"] != HOSTED_CLIPBOARD or report["desktop"] != "hosted-input"
            or report["status"] != "passed"):
        return False
    check = report["checks"]["L217"]
    origin = check["origin"]
    loopback = re.fullmatch(r"http://127\.0\.0\.1:([1-9][0-9]{0,4})", origin)
    if loopback is None or int(loopback[1]) > 65535:
        return False
    for phase, route in (("initial", START), ("shortcut", SHORTCUT), ("address_menu", ADDRESS_MENU)):
        result = check[phase]
        if (result["expected_address"] != origin + route
                or result["address_matches"] is not True or result["title_matches"] is not True
                or any(type(result[field]) is not int or result[field] < 1
                       for field in ("document_get", "renderer_ready"))
                or type(result["draft_get"]) is not int or result["draft_get"] != 0):
            return False
        if phase != "initial" and (result["clipboard_roundtrip"] is not True
                                   or result["clipboard_preserved"] is not True):
            return False
    return check["address_menu"]["command"] == MENU_LABEL


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    args.timeout = 8
    try:
        if any(key in os.environ for key in ("ASTRA_DIAGNOSTIC_DESKTOP", STATION_ENV, PROFILE_ENV)):
            raise SmokeFailure("The foreground Paste and go probe requires a fresh hosted worker")
        require_hosted_candidate(args.exe)
        isolated = HostedInput()
    except (OSError, SmokeFailure, subprocess.SubprocessError) as error:
        parser.error(str(error))
    args.out.mkdir(parents=True, exist_ok=False)

    sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "benchmarks"))
    from runner import Browser as BenchmarkBrowser, Unsupported, verify_profile_policy

    report = {"sha256": os.environ["ASTRA_BUILD_SHA256"], "clipboard_scope": HOSTED_CLIPBOARD,
              "desktop": "hosted-input", "checks": {}}
    try:
        verify_profile_policy(BenchmarkBrowser("Astra", args.exe, ""))
        with disposable_workspace() as root, loopback_fixture() as fixture:
            fixture.gets = Counter()
            fixture.connects = Counter()
            fixture.RequestHandlerClass = AddressFixture
            test = PasteGoRun(args, fixture, root / "profile", isolated)
            report["checks"]["L217"] = test.report
            test.run()
        report["status"] = "passed"
    except (OSError, SmokeFailure, subprocess.SubprocessError, Unsupported, ValueError) as error:
        report.update(status="failed", failure=str(error))
    rendered = json.dumps(report, indent=2)
    (args.out / "results.json").write_text(rendered + "\n", encoding="utf-8")
    print(rendered, flush=True)
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
