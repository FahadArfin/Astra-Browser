"""Inspect Page > Copy clean link availability on four committed fixture URLs.

    python -B tests/isolated_checks.py --exe target/release/astra.exe \
        --out out/copy-clean-eligibility copy_clean_eligibility_live

The probe opens and dismisses the Page submenu. It never activates a clipboard
command or reads clipboard data. Use the hosted address probe for copy readback.
"""

import argparse
from collections import Counter
import ctypes
from ctypes import wintypes as w
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from unittest.mock import patch

from address_ops_live import AddressFixture, AddressRun, MF_BYPOSITION, MF_UNAVAILABLE
from features import VK_ESCAPE
from isolated_checks import check_desktop
from smoke import Browser, SmokeFailure, bind, loopback_fixture, win_error
from wheel_live import IsolatedWheel
from wizard import WM_CHAR, WM_CONTEXTMENU, assert_equal


COMMAND = "Copy &clean link"
CASES = (
    ("tracked_page", "one", "?utm_source=fixture&keep=a%2Fb#ordinary", True),
    ("signed_page", "two", "?utm_source=fixture&signature=fixture-marker", False),
    ("sensitive_fragment", "one", "?keep=2#access_token=fixture-marker", False),
    ("ordinary_page", "two", "?keep=2#ordinary", True),
)


class CopyCleanEligibility(AddressRun):
    def page_menu_flags(self):
        assert_equal(self.popup_window(), None, "Popup before opening the frame menu")
        self.isolated.window_thread(self.browser, self.frame)
        self.browser.post(self.frame, WM_CONTEXTMENU, self.frame, -1)
        root = self.wait("owned frame context menu", self.popup_window)
        self.isolated.window_thread(self.browser, root)
        self.browser.post(root, WM_CHAR, ord("p"), 1)  # &Page
        page = self.wait("owned Page submenu", lambda: self.popup_window(exclude=root))
        self.isolated.window_thread(self.browser, page)
        menu, labels = self.address_menu_items(page)
        if labels.count(COMMAND) != 1:
            raise SmokeFailure(f"Expected one {COMMAND!r} command in the Page submenu")
        item_state = bind(self.isolated.user, "GetMenuState", w.UINT, w.HMENU, w.UINT, w.UINT)
        flags = item_state(menu, labels.index(COMMAND), MF_BYPOSITION)
        if flags == 0xFFFFFFFF:
            raise win_error("GetMenuState for Copy clean link")
        self.browser.stroke(page, VK_ESCAPE, True)
        self.wait("Page submenu dismissal", lambda: not self.popup_window(exclude=root))
        if self.popup_window() == root:
            self.browser.stroke(root, VK_ESCAPE, True)
        self.wait("frame menu dismissal", lambda: not self.popup_window())
        return flags

    def exercise(self, report):
        for case, page, query, available in CASES:
            url = self.fixture.url(page) + query
            expected = (f"Astra Fixture {page.title()} \u2014 Astra", url)
            before = self.fixture.beacons(page)
            self.browser.navigate(self.frame, url)
            self.wait(f"committed {case}", lambda: self.fixture.beacons(page) > before
                      and self.browser.state(self.frame) == expected)
            flags = self.page_menu_flags()
            observed = not bool(flags & MF_UNAVAILABLE)
            assert_equal(observed, available, f"Copy clean link availability for {case}")
            assert_equal(self.browser.state(self.frame), expected, "Page after menu dismissal")
            report[case] = {"address": url, "command_enabled": observed, "menu_state": flags}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    if sys.platform != "win32" or not args.exe.is_file() or args.exe.name.lower() != "astra.exe":
        parser.error("Provide an existing Windows Astra executable")
    check_desktop()
    isolated = IsolatedWheel()
    args.out.mkdir(parents=True, exist_ok=False)
    args.timeout = 5
    with args.exe.open("rb") as candidate:
        sha256 = hashlib.file_digest(candidate, "sha256").hexdigest()
    report = {"status": "failed", "sha256": sha256,
              "scope": "Page submenu eligibility on a non-input desktop", "checks": {}}
    try:
        with tempfile.TemporaryDirectory(prefix="astra-copy-clean-menu-") as profile, loopback_fixture() as fixture:
            fixture.gets = Counter()
            fixture.connects = Counter()
            fixture.RequestHandlerClass = AddressFixture
            probe = CopyCleanEligibility(args, fixture, Path(profile), isolated)
            env = {key: value for key, value in os.environ.items() if not key.upper().startswith("WEBVIEW2_")}
            env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = (
                "--disable-background-networking "
                f"--proxy-server=http://127.0.0.1:{fixture.server_port}"
            )
            with patch.dict(os.environ, env, clear=True):
                probe.browser = Browser(
                    probe.native, args.exe, probe.profile, args.out, restore=False,
                    launch_args=("--no-address-menu-clipboard",),
                )
            try:
                probe.frame = probe.wait("owned Astra frame", probe.first_frame)
                probe.exercise(report["checks"])
            finally:
                probe.browser.cleanup()
        report["status"] = "passed"
    except (OSError, RuntimeError, subprocess.SubprocessError) as error:
        report["failure"] = str(error)
        print(f"FAIL  {error}", file=sys.stderr)
    finally:
        (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
