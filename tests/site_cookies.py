"""Check single-cookie deletion from Astra's native Site information toolbar.

    python -B tests/site_cookies.py --exe target/release/astra.exe --out out/site-cookies

One disposable profile and one loopback page. The document reports only
whether its exact cookie name set matches the expected state.
"""

import argparse
import ctypes
from ctypes import wintypes as w
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from features import FeatureRun, IDOK, LB_SETCURSEL, WM_COMMAND
from site_information import COOKIES_AND_SITE_DATA, click_site_action, open_site_subpanel, site_panel
from smoke import SmokeFailure, WM_GETTEXT, bind, loopback_fixture, win_error


PAGE = b"""<!doctype html><meta charset="utf-8"><link rel="icon" href="data:,">
<title>Astra Fixture One</title>
<h1>Local cookie check</h1>
<script>
if (document.cookie === '') {
    for (const name of ['astra_drop', 'astra_keep']) {
        document.cookie = name + '=' + crypto.randomUUID() + '; Path=/; SameSite=Strict';
    }
    const names = () => document.cookie.split(';').map(c => c.trim().split('=')[0]).sort();
    const signal = key => fetch('/smoke/ready/' + key, {credentials:'omit', cache:'no-store'});
    if (names().join(',') === 'astra_drop,astra_keep') {
        signal('one');
        setInterval(() => {
            if (names().join(',') === 'astra_keep') signal('two');
        }, 250);
    }
}
</script>"""


class CookieRun(FeatureRun):
    def open_site_info(self):
        # The SiteInfo glyph sits immediately left of the owned address edit.
        # Derive its center from the control, independent of desktop position.
        user = ctypes.WinDLL("user32", use_last_error=True)
        client = bind(user, "ScreenToClient", w.BOOL, w.HWND, ctypes.POINTER(w.POINT))
        edit = self.browser.address(self.frame)
        rect = w.RECT()
        if not edit or not self.native.window_rect(edit, ctypes.byref(rect)):
            raise SmokeFailure("Astra's address control is unavailable")
        point = w.POINT(
            rect.left - (rect.bottom - rect.top), (rect.top + rect.bottom) // 2
        )
        self.browser.require_owned(self.frame)
        if not client(self.frame, ctypes.byref(point)):
            raise win_error("ScreenToClient")
        if not (0 < point.x < 32768 and 0 < point.y < 32768):
            raise SmokeFailure("Site information button is outside the toolbar")
        where = point.x | (point.y << 16)
        self.browser.post(self.frame, 0x0201, 1, where)  # WM_LBUTTONDOWN
        self.browser.post(self.frame, 0x0202, 0, where)  # WM_LBUTTONUP
        data = open_site_subpanel(self, site_panel(self), COOKIES_AND_SITE_DATA, COOKIES_AND_SITE_DATA)
        click_site_action(self, data, "Review cookies")

    def detail(self, dialog):
        edit = self.wait("dialog text", lambda: self.child(dialog, "Edit"))
        text = ctypes.create_unicode_buffer(2048)
        self.browser.send(edit, WM_GETTEXT, len(text), text)
        return text.value

    def verify(self, checks):
        with self.session("loopback"):
            checks.append("The empty profile accepted exactly two synthetic cookies")
            self.open_site_info()
            picker = self.dialog("Site cookies")
            control, rows = self.list_rows(picker)
            # Avoid printing native rows or dialog bodies even on failure.
            names = [row.split(" · ", 1)[0] for row in rows]
            if sorted(names) != ["astra_drop", "astra_keep"]:
                raise SmokeFailure("Expected exactly the two synthetic cookie names")
            if any("Host only" not in row or "SameSite Strict" not in row for row in rows):
                raise SmokeFailure("Cookie scope or SameSite policy missing")
            checks.append("Both cookie names showed host-only scope and SameSite Strict")
            index = names.index("astra_drop")
            if self.scalar(control, LB_SETCURSEL, index) != index:
                raise SmokeFailure("Cookie row selection failed")
            self.browser.post(picker, WM_COMMAND, IDOK)
            confirm = self.dialog("Delete cookie")
            message = self.detail(confirm)
            if "astra_drop" not in message or "astra_keep" in message:
                raise SmokeFailure(
                    "Delete confirmation did not identify the selected cookie"
                )
            if "SameSite Strict" not in message or "Expires  " not in message:
                raise SmokeFailure("Missing SameSite or expiry at confirmation")
            if self.fixture.beacons("two"):
                raise SmokeFailure("A cookie disappeared before confirmation")
            self.browser.post(confirm, WM_COMMAND, IDOK)
            done = self.dialog("Site cookies")
            if "Cookie deleted." not in self.detail(done):
                raise SmokeFailure("Astra did not confirm cookie deletion")
            self.close_dialog(done)
            checks.append("Confirmed deletion of the selected cookie")
            before = self.fixture.beacons("two")
            self.wait(
                "only the other cookie in the live page",
                lambda: self.fixture.beacons("two") > before,
            )
            if self.fixture.beacons("one") != 1:
                raise SmokeFailure("Fixture was reseeded during deletion")
            checks.append("The same page observed exactly the remaining cookie")


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=Path("out/site-cookies"))
    parser.add_argument("--timeout", type=float, default=20)
    args = parser.parse_args()
    args.exe = args.exe.resolve()
    if sys.platform != "win32" or not args.exe.is_file():
        parser.error("Run on Windows with an existing Astra executable")
    if not 0 < args.timeout < float("inf"):
        parser.error("--timeout must be positive and finite")
    args.out.mkdir(parents=True, exist_ok=True)
    report = {
        "executable": str(args.exe),
        "sha256": hashlib.sha256(args.exe.read_bytes()).hexdigest(),
        "checks": [],
    }
    try:
        with (
            tempfile.TemporaryDirectory(
                prefix="astra-cookies-", ignore_cleanup_errors=True
            ) as temp,
            loopback_fixture() as server,
        ):
            server.html = PAGE
            CookieRun(args, server, Path(temp)).verify(report["checks"])
        report["status"] = "passed"
    except (OSError, SmokeFailure, subprocess.SubprocessError) as error:
        report.update(status="failed", failure=str(error))
    result = json.dumps(report, indent=2)
    (args.out / "results.json").write_text(result + "\n", encoding="utf-8")
    print(result)
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
